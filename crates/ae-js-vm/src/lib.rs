#![allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::fn_params_excessive_bools,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_arguments,
    clippy::single_match_else,
    clippy::match_same_arms,
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::option_if_let_else,
    clippy::redundant_closure_for_method_calls,
    clippy::cloned_instead_of_copied,
    clippy::implicit_clone,
    clippy::if_not_else,
    clippy::redundant_else,
    clippy::unreadable_literal,
    clippy::match_wildcard_for_single_variants,
    clippy::needless_range_loop,
    clippy::manual_let_else,
    clippy::semicolon_if_nothing_returned,
    clippy::unused_self,
    clippy::redundant_closure,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::needless_collect,
    clippy::map_unwrap_or,
    clippy::wildcard_imports,
    clippy::struct_field_names,
    clippy::trivially_copy_pass_by_ref,
    clippy::return_self_not_must_use,
    clippy::bool_to_int_with_if,
    clippy::unnecessary_wraps,
    clippy::range_plus_one,
    clippy::float_cmp
)]

//! Tier 0 JavaScript interpreter.
//!
//! Spec: ECMA-262 §6.1 (types), §7 (abstract operations), §9.1 (environments),
//! §10.2 (functions), §13–§15 (evaluation), §19–§22 (core builtins), Annex B.2.
//! Values are NaN-boxed. Objects live in the `ae-gc` cage; a slot's compressed
//! bits are rebuilt from its [`ae_gc::GcField`] after a moving collection.
//!
//! Promise objects (ECMA-262 §27.2) are present for the constructor,
//! `then`/`catch`/`finally`, `Promise.resolve`, and `Promise.reject`. Reaction
//! and thenable jobs use the realm's FIFO microtask checkpoint after the
//! outermost script. Modules, `async`, generators, `Proxy`, `Intl`, `Date`,
//! `SharedArrayBuffer`, `Atomics`, and `Temporal` are present in this tier.

//! Host rejection tracking is also absent. The full promise combinator surface
//! (`Promise.all`, `allSettled`, `any`, `race`, `try`, `withResolvers`,
//! `Promise.prototype.finally`, and `AggregateError`) is installed following
//! ECMA-262 §27.2.4–5 and §20.5.7. `SpeciesConstructor` reads the installed
//! `%Symbol.species%` key following ECMA-262 §7.3.22, and `%Promise%` carries
//! the spec species getter.
//! Typed-array `map`, `filter`, `slice`, and `subarray` use
//! the receiver's constructor. `from`, `of`,
//! `reduce`, `reduceRight`, `sort`, `find`, `findIndex`, `some`, `every`,
//! `keys`, `entries`, `findLast`, `findLastIndex`, `copyWithin`, `lastIndexOf`,
//! `toReversed`, `toSorted`, and `with` are present. `toReversed`, `toSorted`,
//! and `with` keep the same element type. `DataView` and the eleven typed-array kinds,
//! including `BigInt64Array` and `BigUint64Array`, are present.
//! Direct and indirect `eval` are implemented within the Tier 0 environment model
//! (ECMA-262 §19.2.1–19.2.1.1). An x86-64 or executing JIT is absent. The arm64
//! image from `ae-jit-masm` is not mapped or run.

mod bigint;
mod buffer;
mod cell;
mod date;
mod exec;
pub mod frame;
mod import_map;
mod intl;
mod module_rec;
mod name;

mod native;
mod regex_cache;
mod temporal;
mod value;

pub use exec::{
    ConsoleHost, ConsoleLevel, ConsoleRecord, EvalOutcome, FetchHost, HostFetchRequest,
    HostFetchResponse, HostMouseEvent, Realm, RealmSnapshot, TimerOutcome, VmError,
};

pub use exec::jit;

/// Resolves `spec` against the directory of `base` the same way module evaluation does.
///
/// # Errors
/// The specifier is not a relative or absolute path.
pub fn resolve_module_specifier(base: &str, spec: &str) -> Result<String, String> {
    crate::module_rec::resolve_specifier(base, spec).map_err(|err| err.message)
}

/// Outcome of loading a dynamically connected `<link rel="stylesheet">`
/// element.
///
/// A pending document navigation requested by JavaScript (`window.location.href = ...`,
/// `location.assign(...)`, `location.replace(...)`, or `location.reload()`).
///
/// Spec: WHATWG HTML §7.2.4 (`Location` interface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingLocationNavigation {
    /// Resolved target URL (or current URL for `location.reload()`).
    pub url: String,
    /// `true` for `location.replace(...)` (replace current session history entry).
    pub replace: bool,
    /// `true` for `location.reload()`.
    pub reload: bool,
}

/// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedStylesheetOutcome {
    /// The element is no longer a connected active stylesheet link; fire no event.
    Skip,
    /// The stylesheet loaded (or no external resource loader is attached); fire `load`.
    Loaded,
    /// The stylesheet failed to load (network error or HTTP failure); fire `error`.
    Failed,
}

/// Which storage area family a web-facing `Storage` object uses.
///
/// Spec: WHATWG HTML §12.2.1 (`Storage.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebStorageType {
    /// Persistent origin storage backing `localStorage`.
    Local,
    /// Traversable session storage backing `sessionStorage`.
    Session,
}

/// Failure reported by the embedder's Web Storage implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebStorageHostError {
    /// The document is not allowed to access storage.
    Security(String),
    /// The write would exceed the storage bottle quota.
    QuotaExceeded {
        /// Encoded bytes the write would use.
        used: u64,
        /// Bottle quota in encoded bytes.
        quota: u64,
    },
    /// Transactional or corruption failure in the backing storage service.
    Storage(String),
}

/// Host backing store for the web-facing `Storage` exotic objects.
///
/// Keys and values cross this boundary as exact UTF-16 code units. The VM's
/// ECMAScript strings currently represent Unicode scalar values, so strings
/// created by script always round-trip; host tests may additionally use the
/// runtime API to represent lone surrogates exactly. Implementations must not
/// normalize, replace, or drop code units.
pub trait WebStorageHost {
    /// Marks the storage object as opened by the `Window` getter and validates access.
    fn open(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError>;
    /// `Storage.length`.
    fn length(&mut self, area: WebStorageType) -> Result<usize, WebStorageHostError>;
    /// The key at `index`, or `None` outside the map.
    fn key(
        &mut self,
        area: WebStorageType,
        index: usize,
    ) -> Result<Option<Vec<u16>>, WebStorageHostError>;
    /// Ordered exact UTF-16 keys.
    fn keys(&mut self, area: WebStorageType) -> Result<Vec<Vec<u16>>, WebStorageHostError>;
    /// Exact value for `key`, or `None`.
    fn get(
        &mut self,
        area: WebStorageType,
        key: &[u16],
    ) -> Result<Option<Vec<u16>>, WebStorageHostError>;
    /// Sets `key` to `value` atomically.
    fn set(
        &mut self,
        area: WebStorageType,
        key: &[u16],
        value: &[u16],
    ) -> Result<(), WebStorageHostError>;
    /// Removes `key`; missing keys are a successful no-op.
    fn remove(&mut self, area: WebStorageType, key: &[u16]) -> Result<(), WebStorageHostError>;
    /// Clears the area.
    fn clear(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError>;
}

/// Failure reported by the embedder's DOM implementation.
///
/// Spec: WHATWG DOM §2.9 (`DOMException` names). [`DomHostError::TypeMismatch`]
/// becomes a JavaScript `TypeError`; every other variant becomes a
/// `DOMException` carrying the cited `name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomHostError {
    /// The receiver or argument has the wrong node or value type. DOM
    /// interfaces raise `TypeError` for these (Web IDL §3.7.1).
    TypeMismatch(String),
    /// The handle is stale, or the child is not in the parent
    /// (`NotFoundError`, WHATWG DOM §4.2.3).
    NotFound(String),
    /// The operation would violate a tree constraint
    /// (`HierarchyRequestError`, WHATWG DOM §4.2.3).
    HierarchyRequest(String),
    /// A name failed the DOM character production
    /// (`InvalidCharacterError`, WHATWG DOM §4.6).
    InvalidCharacter(String),
    /// A namespace or qualified name violated a DOM namespace constraint
    /// (`NamespaceError`, WHATWG DOM §1.4 and §4.5).
    Namespace(String),
    /// The operation is not supported for this node
    /// (`NotSupportedError`, WHATWG DOM §4.2.2 and §4.4).
    NotSupported(String),
    /// An offset is past the node's length or splits a Unicode scalar
    /// (`IndexSizeError`, WHATWG DOM §5.2, §5.6, §4.10, and Selection API
    /// §Selection interface).
    IndexSize(String),
    /// A selector argument failed to parse
    /// (`SyntaxError`, WHATWG DOM §4.2.6 and §4.6).
    Syntax(String),
    /// A boundary-point container is a node kind the operation forbids
    /// (`InvalidNodeTypeError`, WHATWG DOM §5.6).
    InvalidNodeType(String),
    /// The operation needs both boundary points in one tree
    /// (`WrongDocumentError`, WHATWG DOM §5.6).
    WrongDocument(String),
    /// The node's current state cannot accept the operation
    /// (`InvalidStateError`, WHATWG DOM §5.6).
    InvalidState(String),
    /// Any other embedder failure (`UnknownError`).
    Host(String),
}

impl std::fmt::Display for DomHostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TypeMismatch(message)
            | Self::NotFound(message)
            | Self::HierarchyRequest(message)
            | Self::InvalidCharacter(message)
            | Self::Namespace(message)
            | Self::NotSupported(message)
            | Self::IndexSize(message)
            | Self::Syntax(message)
            | Self::InvalidNodeType(message)
            | Self::WrongDocument(message)
            | Self::InvalidState(message)
            | Self::Host(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DomHostError {}

/// Border box of one element, in CSS pixels, origin at the viewport top-left.
///
/// Spec: CSSOM View §6 (`getBoundingClientRect`) and Geometry Interfaces
/// (`DOMRect`: `x`, `y`, `width`, `height`, with `top`/`left`/`right`/`bottom`
/// derived from those). An element with no box is the zero rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClientRect {
    /// Left edge, CSS pixels from the viewport origin.
    pub x: f64,
    /// Top edge, CSS pixels from the viewport origin.
    pub y: f64,
    /// Border-box width. Zero when the element has no box.
    pub width: f64,
    /// Border-box height. Zero when the element has no box.
    pub height: f64,
}

impl ClientRect {
    /// The rect CSSOM View returns when the element generates no box.
    pub const EMPTY: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };
}

/// Unscaled HTML element metrics before integer rounding, CSSOM View §7.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElementOffsets {
    /// Offset parent handle, if any.
    pub parent: Option<u64>,
    /// First border-box origin relative to the offset parent's padding edge,
    /// with the width and height of the union of all border boxes.
    pub rect: ClientRect,
}

impl ElementOffsets {
    /// An element without a box.
    pub const EMPTY: Self = Self {
        parent: None,
        rect: ClientRect::EMPTY,
    };
}

/// Detailed untransformed box-model and overflow geometry for one element, in CSS pixels.
///
/// Spec: CSSOM View §7 (`client*`, `scroll*`), Resize Observer 1 §3, and Intersection Observer §2.2.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutBoxMetrics {
    /// Whether the element generates at least one rendered layout fragment.
    pub has_box: bool,
    /// Whether the element's principal box is a non-replaced inline box.
    pub is_inline: bool,
    /// Whether the element is `document.documentElement`.
    pub is_root_element: bool,
    /// Whether the element is in the SVG namespace.
    pub is_svg: bool,
    /// Whether `overflow-x` or `overflow-y` establishes an overflow clip (`!= visible`).
    pub clips_overflow: bool,
    /// Whether `writing-mode` has a vertical block flow (`vertical-*` / `sideways-*`).
    pub vertical_writing_mode: bool,
    /// Untransformed layout border box.
    pub border_box: ClientRect,
    /// Top border width in CSS pixels.
    pub border_top: f64,
    /// Right border width in CSS pixels.
    pub border_right: f64,
    /// Bottom border width in CSS pixels.
    pub border_bottom: f64,
    /// Left border width in CSS pixels.
    pub border_left: f64,
    /// Resolved top padding width in CSS pixels.
    pub padding_top: f64,
    /// Resolved right padding width in CSS pixels.
    pub padding_right: f64,
    /// Resolved bottom padding width in CSS pixels.
    pub padding_bottom: f64,
    /// Resolved left padding width in CSS pixels.
    pub padding_left: f64,
    /// Scrollable overflow width inside the padding box.
    pub scroll_width: f64,
    /// Scrollable overflow height inside the padding box.
    pub scroll_height: f64,
}

impl LayoutBoxMetrics {
    /// Empty metrics for disconnected or boxless elements.
    pub const EMPTY: Self = Self {
        has_box: false,
        is_inline: false,
        is_root_element: false,
        is_svg: false,
        clips_overflow: false,
        vertical_writing_mode: false,
        border_box: ClientRect::EMPTY,
        border_top: 0.0,
        border_right: 0.0,
        border_bottom: 0.0,
        border_left: 0.0,
        padding_top: 0.0,
        padding_right: 0.0,
        padding_bottom: 0.0,
        padding_left: 0.0,
        scroll_width: 0.0,
        scroll_height: 0.0,
    };
}

/// One attribute's namespace-qualified identity.
///
/// Spec: WHATWG DOM §4.9 (`Attr.name`, `Attr.localName`, `Attr.prefix`,
/// `Attr.namespaceURI`). [`DomHost::attribute_names_ns`] returns these so the VM
/// can expose qualified names and the `Attr` wrapper's identity parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeName {
    /// Qualified name: `prefix:local` when the attribute has a prefix.
    pub name: String,
    /// Local name after the first colon, or the whole name.
    pub local_name: String,
    /// Namespace prefix, or `None`.
    pub prefix: Option<String>,
    /// Namespace URI, or `None` for the null namespace.
    pub namespace: Option<String>,
}

/// The ten independent HTML constraint-validation flags of one control.
///
/// Spec: WHATWG HTML §4.10.21.1 (`ValidityState`). The host computes these
/// from the control's current value, attributes, and custom validity message;
/// the VM exposes them through a live `ValidityState` platform object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControlValidity {
    /// The control has no value but has a `required` constraint.
    pub value_missing: bool,
    /// The value is not in the syntax required by `type`.
    pub type_mismatch: bool,
    /// The value does not match `pattern`.
    pub pattern_mismatch: bool,
    /// The value is longer than the maximum allowed length.
    pub too_long: bool,
    /// The value is shorter than the minimum allowed length.
    pub too_short: bool,
    /// The value is below `min`.
    pub range_underflow: bool,
    /// The value is above `max`.
    pub range_overflow: bool,
    /// The value does not fit the step grid.
    pub step_mismatch: bool,
    /// The user agent cannot convert the input to a value.
    pub bad_input: bool,
    /// A custom validity message is set.
    pub custom_error: bool,
}

impl ControlValidity {
    /// `ValidityState.valid`: none of the ten flags are set.
    #[must_use]
    pub const fn valid(self) -> bool {
        !(self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error)
    }
}

/// A validated namespaced attribute value that is not attached to an element.
///
/// Spec: WHATWG DOM §4.9 `createAttributeNS` and §1.4 validate and extract. The
/// host has no attribute nodes, so [`DomHost::create_attribute_ns`] returns the
/// validated name parts; the VM keeps them in a detached `Attr` wrapper until
/// `setAttributeNode` attaches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeValue {
    /// Qualified name: `prefix:local` when the attribute has a prefix.
    pub name: String,
    /// Local name after the first colon, or the whole name.
    pub local_name: String,
    /// Namespace prefix, or `None`.
    pub prefix: Option<String>,
    /// Namespace URI, or `None` for the null namespace.
    pub namespace: Option<String>,
    /// Attribute value.
    pub value: String,
}

/// One shadow root's identity as the VM exposes it.
///
/// Spec: WHATWG DOM §4.8 (`ShadowRoot.host`, `ShadowRoot.mode`,
/// `ShadowRoot.slotAssignment`). A host that has no shadow trees reports
/// `None` from [`DomHost::shadow_root_info`], so the VM never invents a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRootInfo {
    /// The host element the root is attached to.
    pub host: u64,
    /// `"open"` or `"closed"`.
    pub mode: String,
    /// `"named"` or `"manual"`.
    pub slot_assignment: String,
    /// `delegatesFocus` flag from `ShadowRootInit`.
    pub delegates_focus: bool,
    /// `serializable` flag from `ShadowRootInit`.
    pub serializable: bool,
    /// `clonable` flag from `ShadowRootInit`.
    pub clonable: bool,
}

/// One selection boundary point: a node handle and a UTF-16 code-unit offset.
///
/// Spec: Selection API §Definition ("anchor", "focus", and boundary points).
/// For a `Text` or `Comment` node the offset counts UTF-16 code units; for any
/// other node it is a child index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionPoint {
    /// Node handle from this host.
    pub node: u64,
    /// UTF-16 offset in character data, or a child index for other nodes.
    pub offset: u32,
}

/// One `MutationObserver.observe` registration, already validated by the VM.
///
/// Spec: WHATWG DOM §4.3.2 `MutationObserverInit`. The VM applies the Web IDL
/// dictionary defaults, the present-member rules that auto-enable `attributes`
/// or `characterData`, and the `TypeError` conditions before calling
/// [`DomHost::observe`], so a host only stores the result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct MutationObserverInit {
    /// Observe descendants of the target.
    pub subtree: bool,
    /// Record child list mutations.
    pub child_list: bool,
    /// Record attribute mutations.
    pub attributes: bool,
    /// Include the previous attribute value.
    pub attribute_old_value: bool,
    /// Limit attribute records to these local names.
    pub attribute_filter: Option<Vec<String>>,
    /// Record character data mutations.
    pub character_data: bool,
    /// Include the previous character data.
    pub character_data_old_value: bool,
}

/// One queued mutation record, in the shape `MutationObserver` exposes.
///
/// Spec: WHATWG DOM §4.3.3. `kind` selects `type`; `target`, the added and
/// removed children, and the sibling fields are host node handles that the VM
/// wraps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationRecord {
    /// `childList`, `attributes`, or `characterData`.
    pub kind: MutationRecordKind,
    /// Node the record was queued on.
    pub target: u64,
    /// Added children for a child list record.
    pub added: Vec<u64>,
    /// Removed children for a child list record.
    pub removed: Vec<u64>,
    /// Previous sibling for a child list record.
    pub previous_sibling: Option<u64>,
    /// Next sibling for a child list record.
    pub next_sibling: Option<u64>,
    /// Attribute local name for an attribute record.
    pub attribute_name: Option<String>,
    /// Attribute namespace for an attribute record.
    pub attribute_namespace: Option<String>,
    /// Previous attribute value or character data, when requested.
    pub old_value: Option<String>,
}

/// Mutation record type (WHATWG DOM §4.3.3, `MutationRecord.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationRecordKind {
    /// `childList`.
    ChildList,
    /// `attributes`.
    Attributes,
    /// `characterData`.
    CharacterData,
}

/// One `CanvasRenderingContext2D.fillRect` or `clearRect` written into a canvas bitmap.
///
/// Spec: WHATWG HTML, the `canvas` element. `bitmap_width` and `bitmap_height`
/// are the current bitmap dimensions. The rectangle is in bitmap pixels.
/// `color` is straight RGBA8 in sRGB (`display_p3 == false`) or Display P3 (`true`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasFill {
    /// Bitmap width in pixels.
    pub bitmap_width: u32,
    /// Bitmap height in pixels.
    pub bitmap_height: u32,
    /// Whether the backing buffer uses `"display-p3"` instead of `"srgb"`.
    pub display_p3: bool,
    /// Rectangle origin x.
    pub x: f64,
    /// Rectangle origin y.
    pub y: f64,
    /// Rectangle width. Negative values flip the rectangle.
    pub width: f64,
    /// Rectangle height. Negative values flip the rectangle.
    pub height: f64,
    /// Straight RGBA8 source color (`[0, 0, 0, 0]` for `clearRect`).
    pub color: [u8; 4],
}

/// Parameters for `CanvasRenderingContext2D.putImageData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasPut<'a> {
    /// Bitmap width in pixels.
    pub bitmap_width: u32,
    /// Bitmap height in pixels.
    pub bitmap_height: u32,
    /// Whether the backing buffer uses `"display-p3"` instead of `"srgb"`.
    pub display_p3: bool,
    /// Destination x offset in canvas pixels.
    pub dx: i64,
    /// Destination y offset in canvas pixels.
    pub dy: i64,
    /// Source `ImageData` width in pixels.
    pub width: u32,
    /// Source `ImageData` height in pixels.
    pub height: u32,
    /// Row-major straight RGBA8 bytes in the context's color space.
    pub rgba: &'a [u8],
}

/// Compositing operator used by Canvas 2D (`globalCompositeOperation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasBlend {
    /// Default Porter-Duff `source-over`.
    #[default]
    SourceOver,
    /// Additive `lighter`.
    Lighter,
    /// `copy`.
    Copy,
    /// `destination-over`.
    DestinationOver,
    /// `source-atop`.
    SourceAtop,
    /// `destination-out`.
    DestinationOut,
}

/// Line cap style (`CanvasRenderingContext2D.lineCap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasLineCap {
    /// `"butt"`.
    #[default]
    Butt,
    /// `"round"`.
    Round,
    /// `"square"`.
    Square,
}

/// Line join style (`CanvasRenderingContext2D.lineJoin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasLineJoin {
    /// `"miter"`.
    #[default]
    Miter,
    /// `"round"`.
    Round,
    /// `"bevel"`.
    Bevel,
}

/// Device-space path command emitted by `CanvasRenderingContext2D`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CanvasPathOp {
    /// Move current point.
    MoveTo { x: f64, y: f64 },
    /// Line segment.
    LineTo { x: f64, y: f64 },
    /// Quadratic Bezier curve.
    QuadTo { cx: f64, cy: f64, x: f64, y: f64 },
    /// Cubic Bezier curve.
    CubicTo {
        c1x: f64,
        c1y: f64,
        c2x: f64,
        c2y: f64,
        x: f64,
        y: f64,
    },
    /// Close current subpath.
    Close,
}

/// Stroke style parameters for [`DomHost::canvas_stroke_path`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasStroke {
    /// Effective stroke width in bitmap pixels.
    pub width: f64,
    /// Line cap.
    pub cap: CanvasLineCap,
    /// Line join.
    pub join: CanvasLineJoin,
    /// Miter limit ratio.
    pub miter_limit: f64,
}

/// Parameters for [`DomHost::canvas_fill_path`] and [`DomHost::canvas_stroke_path`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasPathPaint<'a> {
    /// Bitmap width in pixels.
    pub bitmap_width: u32,
    /// Bitmap height in pixels.
    pub bitmap_height: u32,
    /// Whether the backing buffer uses `"display-p3"` instead of `"srgb"`.
    pub display_p3: bool,
    /// Device-space path operations.
    pub commands: &'a [CanvasPathOp],
    /// Straight RGBA8 color.
    pub color: [u8; 4],
    /// Context `globalAlpha` in `0.0..=1.0`.
    pub alpha: f64,
    /// Context `globalCompositeOperation`.
    pub blend: CanvasBlend,
    /// `true` for even-odd fill rule.
    pub even_odd: bool,
}

/// Parameters for [`DomHost::canvas_draw_image`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasDrawImage {
    /// Destination bitmap width in pixels.
    pub dst_width: u32,
    /// Destination bitmap height in pixels.
    pub dst_height: u32,
    /// Destination color space (`true` for `"display-p3"`).
    pub display_p3: bool,
    /// Source bitmap width in pixels.
    pub src_width: u32,
    /// Source bitmap height in pixels.
    pub src_height: u32,
    /// Source crop rectangle x.
    pub sx: f64,
    /// Source crop rectangle y.
    pub sy: f64,
    /// Source crop rectangle width.
    pub sw: f64,
    /// Source crop rectangle height.
    pub sh: f64,
    /// Destination rectangle x in pre-CTM user space.
    pub dx: f64,
    /// Destination rectangle y in pre-CTM user space.
    pub dy: f64,
    /// Destination rectangle width in pre-CTM user space.
    pub dw: f64,
    /// Destination rectangle height in pre-CTM user space.
    pub dh: f64,
    /// Current 2D affine transform `[a, b, c, d, e, f]`.
    pub transform: [f64; 6],
    /// Context `globalAlpha` in `0.0..=1.0`.
    pub alpha: f64,
    /// Context `globalCompositeOperation`.
    pub blend: CanvasBlend,
}

/// Host owning the document behind the JavaScript `document` platform object.
///
/// Spec: WHATWG DOM §4 (nodes), §4.4 (`Node`), §4.5 (`Document`), §4.6
/// (`Element`) and WHATWG HTML §7.3 (`Window.document`). The VM owns object
/// capability, receiver checks, prototypes, and error translation; the host
/// owns the tree. Handles are opaque `u64` values that only the host may
/// interpret. A handle the VM did not receive from this host is rejected by
/// the host, never dereferenced by the VM.
///
/// Fragment parsing and serialization (`innerHTML`/`outerHTML`) are host services
/// like the selector queries (`querySelector`, `querySelectorAll`,
/// `getElementsBy*`, `matches`, `closest`): the VM owns receiver checks, argument
/// conversion, and error names, and the host owns parsing, matching, and
/// serialization. Layout stays outside this lane. The VM
/// owns `Event`/`CustomEvent`, the listener registry, and dispatch; the host
/// reports tree facts only, and `parent` is the single method dispatch needs
/// beyond the node accessors. The boundary is the method list below.
pub trait DomHost {
    /// `Document.createElement(name)`; returns the new element handle.
    fn create_element(&mut self, name: &str) -> Result<u64, DomHostError>;

    /// `Document.createElementNS(namespace, qualifiedName)`; returns the new
    /// element handle. `namespace` is already converted to the nullable
    /// `DOMString?` shape: `None` means the null namespace (the VM also maps the
    /// empty string to `None`). The host validates the qualified name and
    /// reports `InvalidCharacterError`/`NamespaceError`.
    ///
    /// Spec: WHATWG DOM §4.5 `createElementNS`, §1.4 validate and extract.
    fn create_element_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError>;
    /// `Document.createTextNode(data)`; returns the new text handle.
    fn create_text(&mut self, data: &str) -> Result<u64, DomHostError>;
    /// `Document.createDocumentFragment()`, WHATWG DOM §4.12.
    fn create_document_fragment(&mut self) -> Result<u64, DomHostError>;
    /// `Document.createComment(data)`, WHATWG DOM §4.14.
    fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError>;
    /// `Document.createDocumentType(name, publicId, systemId)`, WHATWG DOM §4.13.
    fn create_document_type(
        &mut self,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError>;

    /// `Document.createElement(name)` on `document`, a document node handle.
    ///
    /// Spec: WHATWG DOM §4.5. A realm's platform script can hold more than one
    /// `Document` (`DOMParser`, `createHTMLDocument`), and a creation member runs
    /// against its receiver's document, not an implicit primary one. The default
    /// ignores the routing handle and calls [`DomHost::create_element`], which is
    /// exact for a host that owns a single document.
    fn create_element_in(&mut self, _document: u64, name: &str) -> Result<u64, DomHostError> {
        self.create_element(name)
    }

    /// `Document.createElement(name)` on an XML `document` (a document node
    /// handle). Same name check as `createElement`, but the name keeps its
    /// case and the element's namespace is null (WHATWG DOM §4.5).
    fn create_element_xml_in(&mut self, _document: u64, name: &str) -> Result<u64, DomHostError> {
        let _ = name;
        Err(DomHostError::NotSupported(
            "XML document creation is not supported by this host".to_owned(),
        ))
    }

    /// `Document.createElementNS(namespace, qualifiedName)` on `document`.
    ///
    /// Spec: WHATWG DOM §4.5 and §1.4. Routed like
    /// [`DomHost::create_element_in`].
    fn create_element_ns_in(
        &mut self,
        _document: u64,
        namespace: Option<&str>,
        qualified_name: &str,
    ) -> Result<u64, DomHostError> {
        self.create_element_ns(namespace, qualified_name)
    }

    /// `Document.createTextNode(data)` on `document`, WHATWG DOM §4.5.
    fn create_text_in(&mut self, _document: u64, data: &str) -> Result<u64, DomHostError> {
        self.create_text(data)
    }

    /// `Document.createDocumentFragment()` on `document`, WHATWG DOM §4.12.
    fn create_document_fragment_in(&mut self, _document: u64) -> Result<u64, DomHostError> {
        self.create_document_fragment()
    }

    /// `Document.createComment(data)` on `document`, WHATWG DOM §4.14.
    fn create_comment_in(&mut self, _document: u64, data: &str) -> Result<u64, DomHostError> {
        self.create_comment(data)
    }

    /// `Document.createProcessingInstruction(target, data)` on `document`, WHATWG DOM §4.5.
    /// `Document.createCDATASection(data)` on `document`, WHATWG DOM §4.11.
    fn create_cdata_section_in(
        &mut self,
        _document: u64,
        _data: &str,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "CDATA sections are not supported by this host".to_owned(),
        ))
    }

    fn create_processing_instruction_in(
        &mut self,
        _document: u64,
        _target: &str,
        _data: &str,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "processing instructions are not supported by this host".to_owned(),
        ))
    }

    /// `ProcessingInstruction.target` (WHATWG DOM §4.15).
    fn processing_instruction_target(&mut self, _handle: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported(
            "processing instructions are not supported by this host".to_owned(),
        ))
    }

    /// `Element.setHTMLUnsafe(html)` / `ShadowRoot.setHTMLUnsafe(html)` (WHATWG HTML §13.2.6.4).
    fn set_html_unsafe(&mut self, _handle: u64, _html: &str) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "setHTMLUnsafe is not supported by this host".to_owned(),
        ))
    }

    /// Drains queued `<details>` toggle tasks `(handle, old_state, new_state)`.
    fn drain_details_toggles(&mut self) -> Result<Vec<(u64, String, String)>, DomHostError> {
        Ok(Vec::new())
    }

    /// `Document.createDocumentType(name, publicId, systemId)` on `document`,
    /// WHATWG DOM §4.13.
    fn create_document_type_in(
        &mut self,
        _document: u64,
        name: &str,
        public_id: &str,
        system_id: &str,
    ) -> Result<u64, DomHostError> {
        self.create_document_type(name, public_id, system_id)
    }

    /// Parses `text` as a complete `text/html` document and returns the new
    /// document node's handle.
    ///
    /// Spec: WHATWG DOM Parsing and Serialization §3, `DOMParser.parseFromString`.
    /// The result is a fresh document with its own tree, not the primary one. The
    /// default reports `NotSupportedError` because a single-document host has no
    /// second tree to own.
    fn parse_html_document(&mut self, _text: &str) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host cannot create a second document".to_owned(),
        ))
    }

    /// Parses `text` as an XML document and returns the new document node's
    /// handle.
    ///
    /// Spec: WHATWG DOM Parsing and Serialization §3, `DOMParser.parseFromString`
    /// for `text/xml`, `application/xml`, `application/xhtml+xml`, and
    /// `image/svg+xml`. XML well-formedness failures produce a document whose
    /// root is a `parsererror` element rather than an exception. The default
    /// reports `NotSupportedError` for the same reason as
    /// [`DomHost::parse_html_document`].
    fn parse_xml_document(
        &mut self,
        _text: &str,
        _content_type: &str,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host cannot create a second document".to_owned(),
        ))
    }

    /// Parses the serialized result of an `XSLTProcessor` transformation as a
    /// new XML document, returning `None` when the text is not well-formed XML.
    ///
    /// Spec: WHATWG DOM §9.1 (`XSLTProcessor.transformToDocument`). Unlike
    /// [`DomHost::parse_xml_document`], a parse failure is reported as `None`
    /// so the binding can answer `null` for a failed transformation instead of
    /// returning a `parsererror` document.
    fn xslt_document_from_xml(&mut self, _xml: &str) -> Result<Option<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host cannot create an XSLT result document".to_owned(),
        ))
    }

    /// Parses the serialized result of an `XSLTProcessor` transformation as a
    /// `DocumentFragment` owned by `document`, returning `None` when the output
    /// cannot be parsed.
    ///
    /// Spec: WHATWG DOM §9.1 (`XSLTProcessor.transformToFragment`). The host
    /// parses XML first and may fall back to its HTML fragment parser for an
    /// HTML output document.
    fn xslt_fragment_from_xml(
        &mut self,
        _document: u64,
        _xml: &str,
    ) -> Result<Option<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host cannot create an XSLT result fragment".to_owned(),
        ))
    }

    /// `document.implementation.createHTMLDocument(title)`; returns the new
    /// document node's handle.
    ///
    /// Spec: WHATWG DOM §4.7. `title` is `None` when the argument was omitted, so
    /// the new document's `head` holds no `title` element. A host that owns only
    /// its primary document reports `NotSupportedError`.
    fn create_html_document(&mut self, _title: Option<&str>) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host cannot create a second document".to_owned(),
        ))
    }

    /// `Node.appendChild(child)`, WHATWG DOM §4.2.3 pre-insert.
    fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError>;
    /// `Node.insertBefore(node, child)`, WHATWG DOM §4.2.3 pre-insert with a
    /// `null` reference meaning append. Returns the inserted node's handle.
    fn insert_before(
        &mut self,
        parent: u64,
        node: u64,
        child: Option<u64>,
    ) -> Result<u64, DomHostError>;
    /// `Node.replaceChild(node, child)`, WHATWG DOM §4.2.3 replace. Returns the
    /// removed child's handle.
    fn replace_child(&mut self, parent: u64, node: u64, child: u64) -> Result<u64, DomHostError>;
    /// `Node.cloneNode(deep)`, WHATWG DOM §4.2.2 and §4.4. The clone is
    /// detached and has no parent, but lives in the same host.
    fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError>;
    /// `Document.importNode(node, deep)`, WHATWG DOM §4.5.
    fn import_node(&mut self, doc: u64, handle: u64, deep: bool) -> Result<u64, DomHostError> {
        let _ = (doc, handle, deep);
        Err(DomHostError::NotSupported(
            "importNode requires an owned document".to_owned(),
        ))
    }

    /// `Document.adoptNode(node)` and cross-document pre-insert adoption
    /// (WHATWG DOM §4.2.3 & §4.5). Detaches `handle` from its old parent and,
    /// when moving across documents, migrates its subtree into `doc`, returning
    /// `(new_root_handle, vec_of_(old_handle, new_handle))` so the VM rebinds
    /// live JS wrapper identity.
    fn adopt_node(
        &mut self,
        _doc: u64,
        _handle: u64,
    ) -> Result<(u64, Vec<(u64, u64)>), DomHostError> {
        Err(DomHostError::NotSupported(
            "adoptNode requires an owned document".to_owned(),
        ))
    }
    /// Spec: WHATWG HTML §4.12.3, the template element's inert contents.
    /// Hosts without template elements have no matching receivers.
    fn template_contents(&mut self, _handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// Spec: WHATWG HTML §4.8.5 (`HTMLIFrameElement.contentDocument`) and §4.8.7
    /// (`HTMLObjectElement.contentDocument`). Returns the nested browsing context's
    /// active document handle when one is loaded and connected, else `None`.
    fn content_document(&mut self, _element: u64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// `Document.getElementById(id)`.
    fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError>;

    /// `getElementById` restricted to descendants of `scope`.
    ///
    /// Spec: WHATWG DOM §4.5 gives Document and DocumentFragment this member; the
    /// element-scoped form is this engine's extension. The default walks the subtree with
    /// the primitives above, so a host with no faster index still answers correctly.
    fn get_element_by_id_in(&mut self, scope: u64, id: &str) -> Result<Option<u64>, DomHostError> {
        // Spec: WHATWG DOM §4.2.5 — the empty string is never an element ID.
        if id.is_empty() {
            return Ok(None);
        }
        let mut stack: Vec<u64> = self.children(scope)?.into_iter().rev().collect();
        while let Some(node) = stack.pop() {
            if self.get_attribute(node, "id")?.as_deref() == Some(id) {
                return Ok(Some(node));
            }
            for child in self.children(node)?.into_iter().rev() {
                stack.push(child);
            }
        }
        Ok(None)
    }

    /// `ParentNode.querySelector`, WHATWG DOM §4.2.6.
    ///
    /// `scope` is the document or element the query runs on; the host decides the
    /// candidate set (descendants only) and whether `:scope` names the element. An
    /// invalid selector list is [`DomHostError::Syntax`].
    fn query_selector(&mut self, scope: u64, selector: &str) -> Result<Option<u64>, DomHostError>;

    /// `ParentNode.querySelectorAll`, WHATWG DOM §4.2.6. Results are in tree order.
    fn query_selector_all(&mut self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError>;

    /// Whether `node` is connected (its shadow-including root is a document).
    ///
    /// Spec: WHATWG DOM §4.2.2 (*connected*) and §4.4 (`Node.prototype.isConnected`).
    /// Unlike `Node.contains(document, node)`, connectivity crosses open and
    /// closed `ShadowRoot` host boundaries.
    fn is_connected(&mut self, node: u64) -> Result<bool, DomHostError> {
        let mut cursor = node;
        for _ in 0..4096 {
            if self.node_type(cursor)? == 9 {
                return Ok(true);
            }
            if let Some(parent) = self.parent(cursor)? {
                cursor = parent;
            } else if let Some(info) = self.shadow_root_info(cursor)? {
                cursor = info.host;
            } else {
                return Ok(false);
            }
        }
        Ok(false)
    }

    /// Inclusive descendants of `scope` in shadow-including tree order, limited
    /// to elements. This is an engine-internal traversal used for custom element
    /// upgrade; unlike `querySelectorAll(scope, "*")` it crosses open and closed
    /// shadow boundaries but remains inside template contents' inert trees.
    ///
    /// Spec: WHATWG DOM §4.8, shadow-including tree order, and WHATWG HTML
    /// §4.13.5, try to upgrade an element.
    fn shadow_including_elements(&mut self, scope: u64) -> Result<Vec<u64>, DomHostError> {
        let mut ordered = Vec::new();
        let mut stack = vec![scope];
        while let Some(node) = stack.pop() {
            if self.node_type(node)? == 1 {
                ordered.push(node);
                if let Some(shadow) = self.shadow_root(node)? {
                    stack.push(shadow);
                }
            }
            for child in self.children(node)?.into_iter().rev() {
                stack.push(child);
            }
        }
        Ok(ordered)
    }

    /// `Element.matches`, WHATWG DOM §4.6. `:scope` names the element itself.
    fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError>;

    /// `Element.closest`, WHATWG DOM §4.6: the first element in the inclusive ancestor
    /// chain that matches.
    fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError>;

    /// `getElementsByTagName`, WHATWG DOM §4.2.6. `"*"` matches every descendant element.
    fn get_elements_by_tag_name(
        &mut self,
        scope: u64,
        name: &str,
    ) -> Result<Vec<u64>, DomHostError>;

    /// `getElementsByTagNameNS`, WHATWG DOM §4.2.6.
    ///
    /// `namespace` is the nullable namespace argument already converted by the
    /// VM: `None` is the null namespace (the empty string is normalised to it),
    /// `Some("*")` matches any namespace, and any other value must equal the
    /// element's namespace URI. `local_name` uses `"*"` as its wildcard.
    ///
    /// The default filters the descendants the host already enumerates for
    /// [`DomHost::get_elements_by_tag_name`], so a host with no namespace index
    /// still answers exactly without another tree walk of its own.
    fn get_elements_by_tag_name_ns(
        &mut self,
        scope: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Vec<u64>, DomHostError> {
        let mut found = Vec::new();
        for handle in self.get_elements_by_tag_name(scope, "*")? {
            if let Some(namespace) = namespace
                && namespace != "*"
                && self.namespace_uri(handle)?.as_deref() != Some(namespace)
            {
                continue;
            }
            if namespace.is_none() && self.namespace_uri(handle)?.is_some() {
                continue;
            }
            if local_name != "*" && self.local_name(handle)? != local_name {
                continue;
            }
            found.push(handle);
        }
        Ok(found)
    }

    /// `getElementsByClassName`, WHATWG DOM §4.2.6. Every ASCII-whitespace-separated token
    /// in `names` must be present on the element.
    fn get_elements_by_class_name(
        &mut self,
        scope: u64,
        names: &str,
    ) -> Result<Vec<u64>, DomHostError>;

    /// `Document.getElementsByName`, WHATWG HTML §3.1.1: HTML-namespace descendants
    /// whose `name` attribute equals `name`.
    fn get_elements_by_name(&mut self, scope: u64, name: &str) -> Result<Vec<u64>, DomHostError> {
        const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
        let mut found = Vec::new();
        for handle in self.get_elements_by_tag_name(scope, "*")? {
            if self.namespace_uri(handle)?.as_deref() == Some(HTML_NS)
                && self.get_attribute(handle, "name")?.as_deref() == Some(name)
            {
                found.push(handle);
            }
        }
        Ok(found)
    }

    /// Allocates one host mutation observer and returns its opaque handle.
    ///
    /// Spec: WHATWG DOM §4.3.1 (`new MutationObserver`). The handle is the value
    /// the VM stores on the platform object; a host that does not implement
    /// mutation recording keeps the default error, and the VM's constructor then
    /// reports a host failure instead of fabricating an observer.
    fn create_observer(&mut self) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host does not record mutation records".to_owned(),
        ))
    }

    /// `MutationObserver.observe(target, options)`, WHATWG DOM §4.3.2.
    ///
    /// `options` is already converted and validated by the VM. An unknown
    /// observer or target is [`DomHostError::NotFound`].
    fn observe(
        &mut self,
        _observer: u64,
        _target: u64,
        _options: MutationObserverInit,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host does not record mutation records".to_owned(),
        ))
    }

    /// `MutationObserver.takeRecords()`, WHATWG DOM §4.3.5: remove and return
    /// every record queued for `observer`.
    fn take_records(&mut self, _observer: u64) -> Result<Vec<MutationRecord>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host does not record mutation records".to_owned(),
        ))
    }

    /// `MutationObserver.disconnect()`, WHATWG DOM §4.3.4: remove every
    /// registration for `observer` and empty its record queue.
    fn disconnect_observer(&mut self, _observer: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host does not record mutation records".to_owned(),
        ))
    }

    /// `Element.setAttribute(name, value)`, WHATWG DOM §4.6.
    fn set_attribute(&mut self, handle: u64, name: &str, value: &str) -> Result<(), DomHostError>;
    /// `Element.setAttributeNS(namespace, qualifiedName, value)`, WHATWG DOM §4.9.
    ///
    /// Identity is `(namespace, local name)`; the host validates the qualified
    /// name and reports `InvalidCharacterError`/`NamespaceError`.
    fn set_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<(), DomHostError>;
    /// Validates a namespaced attribute without attaching it.
    ///
    /// Spec: WHATWG DOM §4.9 `createAttribute`/`createAttributeNS` and §1.4
    /// validate and extract. The host has no attribute nodes, so the VM builds a
    /// detached `Attr` wrapper from these validated name parts and only writes
    /// the value when the wrapper is attached.
    fn create_attribute_ns(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        value: &str,
    ) -> Result<AttributeValue, DomHostError>;
    /// Validates a non-namespaced attribute without attaching it.
    ///
    /// Spec: WHATWG DOM §4.9 `createAttribute(localName)`. The name is used
    /// whole (no prefix extraction, no namespace checks); only a name that is
    /// not a valid attribute local name throws `InvalidCharacterError`.
    fn create_attribute(&mut self, name: &str, value: &str)
    -> Result<AttributeValue, DomHostError>;
    /// Whether `document` is an HTML document (WHATWG DOM §4.5). Controls
    /// ASCII-lowercasing in `createElement`/`createAttribute` and the
    /// `contentType` mapping.
    fn document_is_html(&mut self, document: u64) -> Result<bool, DomHostError>;
    /// Spec: WHATWG DOM §4.5. Documents created without HTML parsing
    /// start in no-quirks mode.
    fn document_in_quirks_mode(&mut self, _document: u64) -> Result<bool, DomHostError> {
        Ok(false)
    }
    /// The document's content type (WHATWG DOM §4.5 `contentType`).
    fn document_content_type(&mut self, document: u64) -> Result<String, DomHostError>;
    /// Reads serialized `document.cookie` pairs (WHATWG HTML §3.1.3).
    fn document_cookie(&mut self, document: u64) -> Result<String, DomHostError> {
        let _ = document;
        Ok(String::new())
    }
    /// Applies a `document.cookie = ...` string (WHATWG HTML §3.1.3).
    fn document_set_cookie(&mut self, document: u64, cookie: &str) -> Result<(), DomHostError> {
        let _ = (document, cookie);
        Ok(())
    }
    /// Implements `DOMImplementation.createDocument` (WHATWG DOM §4.5.1): a new
    /// `XMLDocument` whose content type follows `namespace`, with `doctype`
    /// adopted and the root element created from (`namespace`,
    /// `qualified_name`) unless it is empty.
    fn create_document(
        &mut self,
        namespace: Option<&str>,
        qualified_name: &str,
        doctype: Option<u64>,
    ) -> Result<u64, DomHostError>;
    /// `Element.getAttribute(name)`; `None` means no such attribute.
    fn get_attribute(&mut self, handle: u64, name: &str) -> Result<Option<String>, DomHostError>;
    /// `[[CryptographicNonce]]` of `handle` (WHATWG HTML §3.2.6.6).
    fn cryptographic_nonce(&mut self, handle: u64) -> Result<String, DomHostError> {
        Ok(self.get_attribute(handle, "nonce")?.unwrap_or_default())
    }
    /// `Element.getAttributeNS(namespace, localName)`, WHATWG DOM §4.9.
    fn get_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<Option<String>, DomHostError>;
    /// `Element.hasAttributeNS(namespace, localName)`, WHATWG DOM §4.9.
    fn has_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<bool, DomHostError> {
        self.get_attribute_ns(handle, namespace, local_name)
            .map(|value| value.is_some())
    }
    /// `Element.removeAttributeNS(namespace, localName)`, WHATWG DOM §4.9.
    /// A missing attribute is a successful no-op.
    fn remove_attribute_ns(
        &mut self,
        handle: u64,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Result<(), DomHostError>;

    /// `Element.removeAttribute(name)`, WHATWG DOM §4.6. A missing attribute is
    /// a successful no-op, but an invalid name is still
    /// [`DomHostError::InvalidCharacter`].
    fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError>;

    /// `Element.getAttributeNames()`: the element's qualified attribute names
    /// in insertion order, WHATWG DOM §4.6. A foreign attribute keeps its prefix
    /// (`xlink:href`), because that is also what `getAttribute` accepts.
    fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError>;

    /// `Element.getAttributeNames()` with each attribute's namespace identity,
    /// in insertion order, WHATWG DOM §4.9. The qualified name includes the
    /// prefix, so `xlink:href` reports its prefix and XLink namespace.
    fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError>;

    /// `Element.className` getter, WHATWG DOM §4.6: the `class` attribute, or the
    /// empty string when it is absent.
    fn class_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        Ok(self.get_attribute(handle, "class")?.unwrap_or_default())
    }

    /// `Element.className` setter, WHATWG DOM §4.6: sets the `class` attribute.
    fn set_class_name(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        self.set_attribute(handle, "class", value)
    }

    /// `Element.tagName`, WHATWG DOM §4.6: the qualified name, ASCII-uppercased
    /// for HTML elements. Identical to [`DomHost::node_name`] for an element.
    fn tag_name(&mut self, handle: u64) -> Result<String, DomHostError> {
        if self.node_type(handle)? != 1 {
            return Err(DomHostError::TypeMismatch(
                "node is not an element".to_owned(),
            ));
        }
        self.node_name(handle)
    }

    /// `Element.localName`, WHATWG DOM §4.6: the name as stored, which is
    /// ASCII-lowercase for HTML elements and verbatim otherwise. The VM answers
    /// `null` for a non-element receiver (DOM §4.4, `Node.localName`).
    fn local_name(&mut self, handle: u64) -> Result<String, DomHostError>;

    /// `Element.namespaceURI`, WHATWG DOM §4.6: `None` means the null namespace.
    ///
    /// Elements parsed by this engine's HTML tree builder always have a
    /// namespace; `createElementNS` may create an element in the null namespace
    /// or in any URI. The VM answers `null` for a non-element receiver.
    fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError>;

    /// `Element.prefix` / `Node.prefix`, WHATWG DOM §4.4 and §4.6. An element
    /// created from a qualified name (`createElementNS('urn:x', 'p:div')`)
    /// reports `p`; every other node reports `None`.
    fn prefix(&mut self, _handle: u64) -> Result<Option<String>, DomHostError> {
        Ok(None)
    }

    /// `Node.ownerDocument`, WHATWG DOM §4.4: the node's document. The default
    /// is the primary document, which is exact for a host that owns only one;
    /// a multi-document host overrides it to answer from the node's own tree.
    /// The VM answers `null` for a document receiver before calling.
    fn owner_document(&mut self, _handle: u64) -> Result<u64, DomHostError> {
        Ok(self.handle_of_document())
    }

    /// `Document.forms`, WHATWG HTML §4.10.4: every `form` element in tree order.
    ///
    /// The default answers no forms, which is right for a host without an HTML
    /// form model.
    fn forms(&mut self) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    /// The listed elements whose form owner is `form`, in tree order.
    ///
    /// Spec: WHATWG HTML §4.10.18.3 (`form.elements` and form ownership). The
    /// default answers none.
    fn form_controls(&mut self, _form: u64) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    /// The element's form owner, WHATWG HTML §4.10.18.3; `None` is no owner.
    fn form_owner(&mut self, _handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// A form control's IDL `value`, WHATWG HTML §4.10.18.5.
    ///
    /// The default reflects the `value` content attribute, which is the state a
    /// host without a form model can represent.
    fn control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        Ok(self.get_attribute(handle, "value")?.unwrap_or_default())
    }

    /// Sets a form control's IDL `value`. See [`DomHost::control_value`].
    fn set_control_value(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        self.set_attribute(handle, "value", value)
    }

    /// A checkbox or radio's checkedness, WHATWG HTML §4.10.18.5.
    fn control_checked(&mut self, handle: u64) -> Result<bool, DomHostError> {
        Ok(self.get_attribute(handle, "checked")?.is_some())
    }

    /// Sets checkedness without touching the `checked` content attribute.
    /// See [`DomHost::control_checked`].
    fn set_control_checked(&mut self, handle: u64, checked: bool) -> Result<(), DomHostError> {
        if checked {
            self.set_attribute(handle, "checked", "")
        } else {
            self.remove_attribute(handle, "checked")
        }
    }

    /// Whether a form control's own `disabled` attribute is set, WHATWG HTML
    /// §4.10.18.5. Fieldset inheritance stays with the host entry list.
    fn control_disabled(&mut self, handle: u64) -> Result<bool, DomHostError> {
        Ok(self.get_attribute(handle, "disabled")?.is_some())
    }

    /// Sets a control's own disabled state. The default reflects the attribute.
    fn set_control_disabled(&mut self, handle: u64, disabled: bool) -> Result<(), DomHostError> {
        if disabled {
            self.set_attribute(handle, "disabled", "")
        } else {
            self.remove_attribute(handle, "disabled")
        }
    }

    /// Builds a form's entry list for submission or `FormData`.
    ///
    /// Spec: WHATWG HTML §4.10.22, "constructing the entry list"; `submitter` is
    /// the button whose name/value pair is added, or `None`.
    fn submit_form(
        &mut self,
        _form: u64,
        _submitter: Option<u64>,
    ) -> Result<Vec<(String, String)>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no form submission model".to_owned(),
        ))
    }

    /// Runs HTML's reset algorithm on `form`, WHATWG HTML §4.10.23.
    fn reset_form(&mut self, _form: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no form reset model".to_owned(),
        ))
    }

    /// `form.checkValidity()` / `control.checkValidity()`, WHATWG HTML §4.10.21.3.
    fn check_validity(&mut self, _node: u64) -> Result<bool, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no constraint validation".to_owned(),
        ))
    }

    /// `form.reportValidity()` / `control.reportValidity()`, WHATWG HTML §4.10.21.3.
    fn report_validity(&mut self, _node: u64) -> Result<bool, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no constraint validation".to_owned(),
        ))
    }

    /// `control.willValidate`, WHATWG HTML §4.10.21.2. A host without a
    /// constraint-validation model reports every control as barred.
    fn control_will_validate(&mut self, _node: u64) -> Result<bool, DomHostError> {
        Ok(false)
    }

    /// `control.validity`, WHATWG HTML §4.10.21.1. The default is an empty,
    /// valid `ValidityState` for hosts without constraint validation.
    fn control_validity(&mut self, _node: u64) -> Result<ControlValidity, DomHostError> {
        Ok(ControlValidity::default())
    }

    /// `control.validationMessage`, WHATWG HTML §4.10.21.2.
    fn control_validation_message(&mut self, _node: u64) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    /// `control.setCustomValidity(error)`, WHATWG HTML §4.10.21.2.
    fn set_control_validity(&mut self, _node: u64, _error: &str) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no constraint validation".to_owned(),
        ))
    }

    /// Currently selected options of a `<select>` control, in tree order
    /// (WHATWG HTML §4.10.7).
    fn selected_options(&mut self, _select: u64) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    /// `HTMLTableElement.caption` getter (WHATWG HTML §4.9.1).
    fn table_caption(&mut self, _table: u64) -> Result<Option<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.caption` setter (WHATWG HTML §4.9.1).
    fn set_table_caption(
        &mut self,
        _table: u64,
        _caption: Option<u64>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.createCaption()` (WHATWG HTML §4.9.1).
    fn create_table_caption(&mut self, _table: u64) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.deleteCaption()` (WHATWG HTML §4.9.1).
    fn delete_table_caption(&mut self, _table: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.tHead` getter (WHATWG HTML §4.9.1).
    fn table_head(&mut self, _table: u64) -> Result<Option<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.tHead` setter (WHATWG HTML §4.9.1).
    fn set_table_head(&mut self, _table: u64, _head: Option<u64>) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.createTHead()` (WHATWG HTML §4.9.1).
    fn create_table_head(&mut self, _table: u64) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.deleteTHead()` (WHATWG HTML §4.9.1).
    fn delete_table_head(&mut self, _table: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.tFoot` getter (WHATWG HTML §4.9.1).
    fn table_foot(&mut self, _table: u64) -> Result<Option<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.tFoot` setter (WHATWG HTML §4.9.1).
    fn set_table_foot(&mut self, _table: u64, _foot: Option<u64>) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.createTFoot()` (WHATWG HTML §4.9.1).
    fn create_table_foot(&mut self, _table: u64) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.deleteTFoot()` (WHATWG HTML §4.9.1).
    fn delete_table_foot(&mut self, _table: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.createTBody()` (WHATWG HTML §4.9.1).
    fn create_table_body(&mut self, _table: u64) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.tBodies` members (WHATWG HTML §4.9.1).
    fn table_bodies(&mut self, _table: u64) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.rows` members (WHATWG HTML §4.9.1).
    fn table_rows(&mut self, _table: u64) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableSectionElement.rows` members (WHATWG HTML §4.9.5–§4.9.7).
    fn table_section_rows(&mut self, _section: u64) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableRowElement.cells` members (WHATWG HTML §4.9.8).
    fn table_row_cells(&mut self, _row: u64) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.insertRow(index)` (WHATWG HTML §4.9.1).
    fn table_insert_row(&mut self, _table: u64, _index: i32) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableElement.prototype.deleteRow(index)` (WHATWG HTML §4.9.1).
    fn table_delete_row(&mut self, _table: u64, _index: i32) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableSectionElement.prototype.insertRow(index)` (WHATWG HTML §4.9.5–§4.9.7).
    fn table_section_insert_row(
        &mut self,
        _section: u64,
        _index: i32,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableSectionElement.prototype.deleteRow(index)` (WHATWG HTML §4.9.5–§4.9.7).
    fn table_section_delete_row(&mut self, _section: u64, _index: i32) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableRowElement.prototype.insertCell(index)` (WHATWG HTML §4.9.8).
    fn table_row_insert_cell(&mut self, _row: u64, _index: i32) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableRowElement.prototype.deleteCell(index)` (WHATWG HTML §4.9.8).
    fn table_row_delete_cell(&mut self, _row: u64, _index: i32) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableRowElement.rowIndex` (WHATWG HTML §4.9.8).
    fn table_row_index(&mut self, _row: u64) -> Result<i32, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableRowElement.sectionRowIndex` (WHATWG HTML §4.9.8).
    fn table_row_section_index(&mut self, _row: u64) -> Result<i32, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLTableCellElement.cellIndex` (WHATWG HTML §4.9.9).
    fn table_cell_index(&mut self, _cell: u64) -> Result<i32, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML tables".to_owned(),
        ))
    }

    /// `HTMLDialogElement.show()` (WHATWG HTML §4.11).
    fn dialog_show(&mut self, _dialog: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.showModal()` (WHATWG HTML §4.11).
    fn dialog_show_modal(&mut self, _dialog: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.close(returnValue)` (WHATWG HTML §4.11).
    fn dialog_close(
        &mut self,
        _dialog: u64,
        _return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.requestClose(returnValue)` (WHATWG HTML §4.11).
    fn dialog_request_close(
        &mut self,
        _dialog: u64,
        _return_value: Option<&str>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.returnValue` getter (WHATWG HTML §4.11).
    fn dialog_return_value(&mut self, _dialog: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.returnValue` setter (WHATWG HTML §4.11).
    fn set_dialog_return_value(&mut self, _dialog: u64, _value: &str) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.closedBy` computed getter (WHATWG HTML §4.11).
    fn dialog_closed_by(&mut self, _dialog: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `HTMLDialogElement.closedBy` setter; reflects the `closedby` content
    /// attribute (`[ReflectSetter]`, WHATWG HTML §4.11).
    fn set_dialog_closed_by(&mut self, _dialog: u64, _value: &str) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no HTML dialogs".to_owned(),
        ))
    }

    /// `Element.innerHTML` getter, WHATWG DOM §4.6, as serialized by WHATWG HTML
    /// §13.3. A `<template>` receiver serializes its template contents.
    fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError>;

    /// `Element.innerHTML` setter, WHATWG DOM §4.6: parse `html` in the
    /// element's context and replace all its children.
    fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError>;

    /// `Element.outerHTML` getter, WHATWG DOM §4.6 and WHATWG HTML §13.3.
    fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError>;

    /// `XMLSerializer.prototype.serializeToString(node)` (W3C DOM Parsing & Serialization §4).
    fn serialize_xml(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.outer_html(handle)
    }

    /// `Node.nodeValue` getter, WHATWG DOM §4.4: character data for `Text` and
    /// `Comment`, `None` (`null` in JavaScript) for every other node kind.
    ///
    /// `Text` and `Comment` data is exactly [`DomHost::text_content`] for those
    /// nodes, so the default is the whole getter.
    fn node_value(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
        match self.node_type(handle)? {
            3 | 8 => Ok(Some(self.text_content(handle)?)),
            _ => Ok(None),
        }
    }

    /// `Node.nodeValue` setter, WHATWG DOM §4.4. A `Text` or `Comment` node
    /// replaces its data; every other receiver is a no-op (the VM substitutes
    /// the empty string for a `null` value before this method runs).
    fn set_node_value(&mut self, handle: u64, value: &str) -> Result<(), DomHostError> {
        if matches!(self.node_type(handle)?, 3 | 8) {
            self.set_text_content(handle, value)?;
        }
        Ok(())
    }

    /// `Node.textContent` getter, WHATWG DOM §4.4.
    ///
    /// The host returns the element's descendant text, a text node's data, or
    /// the empty string for a document. The VM substitutes `null` for a
    /// document because the interface getter requires it.
    fn text_content(&mut self, handle: u64) -> Result<String, DomHostError>;
    /// `Node.textContent` setter, WHATWG DOM §4.4. A document is a no-op and
    /// is handled by the VM before this method runs.
    fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError>;
    /// `Text.splitText(offset)`, WHATWG DOM §4.11, split a `Text` node.
    ///
    /// `node` is a `Text` handle, branded by the VM. The host shortens it to the
    /// first `offset` code units, creates the tail node, inserts it after `node`
    /// when `node` has a parent, rewrites every live range and the selection
    /// (including the parent-index point the insertion creates), and queues the
    /// `characterData` record. Returns the new node's handle.
    ///
    /// A host that cannot maintain the live range registry reports
    /// `NotSupportedError` instead of splitting without the §4.11 step 7 steps.
    fn split_text(&mut self, _node: u64, _offset: u32) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "splitText is not implemented by this host".to_owned(),
        ))
    }
    /// `CharacterData` replace-data (WHATWG DOM §4.10): replace `count` UTF-16
    /// code units at `offset` with `data`, adjusting live range boundaries.
    fn replace_data_range(
        &mut self,
        _node: u64,
        _offset: u32,
        _count: u32,
        _data: &str,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "replaceData is not implemented by this host".to_owned(),
        ))
    }
    /// `ParentNode.replaceChildren` core, WHATWG DOM §4.2.3 (`replace all`).
    ///
    /// `node` is a fragment (already filled with the new children) or `None`.
    fn replace_all(&mut self, _parent: u64, _node: Option<u64>) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "replaceChildren is not implemented by this host".to_owned(),
        ))
    }
    /// `Text.wholeText`, WHATWG DOM §4.11.
    fn whole_text(&mut self, _node: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported(
            "wholeText is not implemented by this host".to_owned(),
        ))
    }
    /// `Node.normalize()`, WHATWG DOM §4.4.
    ///
    /// The host removes empty `Text` descendants and merges each run of
    /// contiguous `Text` siblings into the first node of the run, rewriting live
    /// range and selection points exactly as §4.4 steps 5–6 require.
    fn normalize(&mut self, _node: u64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "normalize is not implemented by this host".to_owned(),
        ))
    }
    /// `Node.removeChild(child)`, WHATWG DOM §4.2.3 pre-remove.
    fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError>;
    /// `Node.nodeType`, WHATWG DOM §4.4.
    fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError>;
    /// `Node.nodeName`, WHATWG DOM §4.4.
    fn node_name(&mut self, handle: u64) -> Result<String, DomHostError>;
    /// The document node's handle. `Document` is always `[SameObject]`.
    fn handle_of_document(&mut self) -> u64;

    /// Finish font selection, resource loading and layout of the active document.
    ///
    /// Spec: CSS Font Loading 3 §3.4. A failed face is a settled resource.
    /// Hosts without a rendering environment cannot perform this update.
    fn update_font_layout(&mut self) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("No document layout view".into()))
    }

    /// `Document.documentElement`, or `None` when this host has no element child.
    ///
    /// The VM omits the property when this returns `None` instead of exposing
    /// a stub. The default implements that omission.
    fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// `Document.body`, or `None` when this host has no body element.
    ///
    /// Omitted like [`DomHost::document_element`].
    fn body(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// The element that currently holds focus; `None` while focus rests on the
    /// viewport.
    ///
    /// Spec: WHATWG HTML §6.6.2, "focused area of the document". The VM reads it
    /// to build the `blur`, `focusout`, `focus`, `focusin` sequence of
    /// `HTMLElement.focus()` and `HTMLElement.blur()` and to answer
    /// `Document.activeElement`.
    ///
    /// [`DomHost::set_focused_element`] only runs after
    /// [`DomHost::is_focusable`] accepts the target, so an implementation must
    /// treat a slot whose node was removed as cleared focus rather than report a
    /// stale handle.
    fn focused_element(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// Whether `handle` is a focusable area, WHATWG HTML §6.6.2.
    ///
    /// `focus()` is a no-op for a non-focusable element: no event fires and the
    /// focused element does not change.
    fn is_focusable(&mut self, _handle: u64) -> Result<bool, DomHostError> {
        Ok(false)
    }

    /// Designates `handle` as the document's focused element, or clears focus
    /// (back to the viewport) when it is `None`.
    ///
    /// The VM runs the focusability check ([`DomHost::is_focusable`]) and fires
    /// the `blur`/`focusout` events before this method, then `focus`/`focusin`
    /// after it, so a host stores the destination and drops the previous one.
    /// Spec: WHATWG HTML §6.6.4, focus update steps.
    fn set_focused_element(&mut self, _handle: Option<u64>) -> Result<(), DomHostError> {
        Ok(())
    }

    /// `document.documentElement` for the `document` node handle.
    ///
    /// Spec: WHATWG DOM §4.5. The default ignores the routing handle and calls
    /// [`DomHost::document_element`], which is exact for a single-document host.
    fn document_element_of(&mut self, _document: u64) -> Result<Option<u64>, DomHostError> {
        self.document_element()
    }

    /// `document.body` for the `document` node handle, WHATWG HTML `Document.body`.
    ///
    /// Routed like [`DomHost::document_element_of`].
    fn body_of(&mut self, _document: u64) -> Result<Option<u64>, DomHostError> {
        self.body()
    }

    /// `Node.parentNode`; `None` is the legitimately disconnected root.
    fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError>;
    /// `Node.childNodes` in tree order. The VM snapshots this per access; the
    /// returned `NodeList` is not live.
    fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError>;
    /// `Node.firstChild`; `None` is the legitimately childless node.
    fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError>;
    /// `Node.nextSibling`; `None` is the legitimately last child.
    fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError>;

    /// `Document.doctype`, WHATWG DOM §4.5. A well-formed document has at most
    /// one document-type child.
    fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// `document.doctype` for the `document` node handle, WHATWG DOM §4.5.
    ///
    /// Routed like [`DomHost::document_element_of`].
    fn doctype_of(&mut self, _document: u64) -> Result<Option<u64>, DomHostError> {
        self.doctype()
    }

    /// `Node.contains(other)`, WHATWG DOM §4.4: `other` is `ancestor`, or a
    /// descendant in tree order.
    fn contains(&mut self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
        let mut seen = std::collections::HashSet::new();
        let mut cursor = Some(node);
        while let Some(current) = cursor {
            if current == ancestor {
                return Ok(true);
            }
            if !seen.insert(current) {
                return Ok(false);
            }
            cursor = self.parent(current)?;
        }
        Ok(false)
    }

    /// `DocumentType.publicId`, WHATWG DOM §4.13.
    fn doctype_public_id(&mut self, _handle: u64) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    /// `DocumentType.systemId`, WHATWG DOM §4.13.
    fn doctype_system_id(&mut self, _handle: u64) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    /// `Node.lastChild`, from the child list.
    fn last_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.child_nodes(handle)?.pop())
    }

    /// `Node.previousSibling`, from the parent's child list.
    fn previous_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let Some(parent) = self.parent(handle)? else {
            return Ok(None);
        };
        let mut previous = None;
        for sibling in self.child_nodes(parent)? {
            if sibling == handle {
                return Ok(previous);
            }
            previous = Some(sibling);
        }
        Ok(None)
    }

    /// Element children in tree order (`ParentNode.children`).
    fn children(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
        let mut elements = Vec::new();
        for child in self.child_nodes(handle)? {
            if self.node_type(child)? == 1 {
                elements.push(child);
            }
        }
        Ok(elements)
    }

    /// `ParentNode.firstElementChild`.
    fn first_element_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.children(handle)?.into_iter().next())
    }

    /// `ParentNode.lastElementChild`.
    fn last_element_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        Ok(self.children(handle)?.pop())
    }

    /// `NonDocumentTypeChildNode.nextElementSibling`.
    fn next_element_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let Some(parent) = self.parent(handle)? else {
            return Ok(None);
        };
        let mut seen = false;
        for sibling in self.child_nodes(parent)? {
            if seen && self.node_type(sibling)? == 1 {
                return Ok(Some(sibling));
            }
            if sibling == handle {
                seen = true;
            }
        }
        Ok(None)
    }

    /// `NonDocumentTypeChildNode.previousElementSibling`.
    fn previous_element_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
        let Some(parent) = self.parent(handle)? else {
            return Ok(None);
        };
        let mut previous = None;
        for sibling in self.child_nodes(parent)? {
            if sibling == handle {
                return Ok(previous);
            }
            if self.node_type(sibling)? == 1 {
                previous = Some(sibling);
            }
        }
        Ok(None)
    }

    // --- `Range` and `StaticRange` (WHATWG DOM §5.6, §5.7) -------------------
    //
    // Live ranges are addressed by an opaque `u64` handle the host mints; the VM
    // never interprets it beyond equality. The host owns the live-range
    // registry, the boundary-point ordering, and the §5.6 tree algorithms, so a
    // stale or cross-document range is a host error, not a VM guess. Boundary
    // offsets are UTF-16 code units in character data and child indexes
    // otherwise (§5.2). `i8` comparison results are -1, 0, or 1.

    /// `Document.createRange()`, §5.6: a new collapsed range at `(document, 0)`.
    ///
    /// `document` must name the host's document node. The returned handle is
    /// live until [`DomHost::range_release`]; a stale handle is
    /// [`DomHostError::NotFound`] everywhere.
    fn create_range(&mut self, document: u64) -> Result<u64, DomHostError>;

    /// Releases a live range handle. Releasing an unknown handle is
    /// [`DomHostError::NotFound`].
    fn range_release(&mut self, range: u64) -> Result<(), DomHostError>;

    /// `AbstractRange.startContainer`, §5.3.
    fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `AbstractRange.startOffset`, §5.3.
    fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError>;

    /// `AbstractRange.endContainer`, §5.3.
    fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `AbstractRange.endOffset`, §5.3.
    fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError>;

    /// `AbstractRange.collapsed`, §5.3.
    fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError>;

    /// `Range.commonAncestorContainer`, §5.6 (get the common ancestor).
    fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `Range.setStart(node, offset)`, §5.6.
    fn range_set_start(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError>;

    /// `Range.setEnd(node, offset)`, §5.6.
    fn range_set_end(&mut self, range: u64, node: u64, offset: u32) -> Result<(), DomHostError>;

    /// `Range.setStartBefore(node)`, §5.6.
    fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.setStartAfter(node)`, §5.6.
    fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.setEndBefore(node)`, §5.6.
    fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.setEndAfter(node)`, §5.6.
    fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.collapse(toStart)`, §5.6.
    fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError>;

    /// `Range.selectNode(node)`, §5.6.
    fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.selectNodeContents(node)`, §5.6.
    fn range_select_node_contents(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.comparePoint(node, offset)`, §5.6: -1, 0, or 1.
    fn range_compare_point(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<i8, DomHostError>;

    /// `Range.compareBoundaryPoints(how, sourceRange)`, §5.6: -1, 0, or 1.
    ///
    /// `how` is the Web IDL `unsigned short` constant (0 through 3); any other
    /// value is [`DomHostError::NotSupported`] (`NotSupportedError`).
    fn range_compare_boundary_points(
        &mut self,
        range: u64,
        how: u16,
        source: u64,
    ) -> Result<i8, DomHostError>;

    /// `Range.cloneContents()`, §5.6: a new `DocumentFragment` handle.
    fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `Range.deleteContents()`, §5.6.
    fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError>;

    /// `Range.extractContents()`, §5.6: a new `DocumentFragment` handle.
    fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `Range.createContextualFragment(string)` (DOM Parsing §6 / WHATWG HTML §13.5):
    /// parses `html` relative to the range's start node (or HTML `body` for an
    /// `Attr`-rooted range when `range == 0`) into a new `DocumentFragment`.
    fn range_create_contextual_fragment(
        &mut self,
        _range: u64,
        _html: &str,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(String::from(
            "Range.createContextualFragment is not supported by this host",
        )))
    }

    /// `Range.insertNode(node)`, §5.6.
    fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError>;

    /// `Range.surroundContents(newParent)`, §5.6.
    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError>;

    /// `Range.toString()`, §5.6 (stringifier).
    fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError>;

    /// `Range.isPointInRange(node, offset)`, §5.6.
    fn range_is_point_in_range(
        &mut self,
        range: u64,
        node: u64,
        offset: u32,
    ) -> Result<bool, DomHostError>;

    /// `Range.intersectsNode(node)`, §5.6.
    fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError>;

    /// `Range.cloneRange()`, §5.6: a new live range with the same points.
    fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError>;

    /// `Range.detach()`, §5.6: a compatibility no-op that keeps the handle live.
    fn range_detach(&mut self, range: u64) -> Result<(), DomHostError>;
    /// `Element.attachShadow(init)`: attach a shadow root to `host` and return
    /// its handle.
    ///
    /// Spec: WHATWG DOM §4.8, attach a shadow root. `mode` is already converted
    /// to `"open"`/`"closed"` and `slot_assignment` to `"named"`/`"manual"`. The
    /// host reports [`DomHostError::NotSupported`] for an element that cannot
    /// host a root or already has one. The default reports every host as
    /// unsupported, and the VM then throws `NotSupportedError`.
    fn attach_shadow(
        &mut self,
        _host: u64,
        _mode: &str,
        _delegates_focus: bool,
        _slot_assignment: &str,
        _serializable: bool,
        _clonable: bool,
    ) -> Result<u64, DomHostError> {
        Err(DomHostError::NotSupported(
            "the element does not support shadow trees".to_owned(),
        ))
    }

    /// `Element.shadowRoot`: the host's open shadow root, or `None`.
    ///
    /// Spec: WHATWG DOM §4.8. A closed root stays hidden, so the default is the
    /// whole getter for a host without shadow trees.
    fn shadow_root(&mut self, _host: u64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// A shadow root's host, mode, and slot assignment; `None` when `root` is
    /// not a shadow root.
    ///
    /// Spec: WHATWG DOM §4.8. [`DomHost::parent`] reports `None` for a shadow
    /// root, so this is how the VM crosses from a shadow tree to its host for
    /// `Node.getRootNode({composed: true})` and `ShadowRoot.host`.
    fn shadow_root_info(&mut self, _root: u64) -> Result<Option<ShadowRootInfo>, DomHostError> {
        Ok(None)
    }

    /// CSSOM §6.4. Style sheet owners in one document or shadow tree.
    fn style_sheet_owners(&mut self, _root: u64) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "Host does not expose CSSOM sheets".to_owned(),
        ))
    }

    /// CSSOM §6.2.1. Returns the flag, or None when there is no associated sheet.
    fn style_sheet_disabled(&mut self, _owner: u64) -> Result<Option<bool>, DomHostError> {
        Err(DomHostError::NotSupported(
            "Host does not expose CSSOM sheets".to_owned(),
        ))
    }

    /// CSSOM §6.2.1. Toggle an associated sheet independently of HTML attributes.
    fn set_style_sheet_disabled(
        &mut self,
        _owner: u64,
        _disabled: bool,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "Host does not expose CSSOM sheets".to_owned(),
        ))
    }

    /// `ShadowRoot.innerHTML` getter: the root's children serialized as HTML.
    ///
    /// Spec: WHATWG DOM §4.8 and WHATWG HTML §13.3.
    fn shadow_inner_html(&mut self, _root: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported(
            "the node is not a shadow root".to_owned(),
        ))
    }

    /// `ShadowRoot.innerHTML` setter: replace the root's children with a parse
    /// of `html`.
    ///
    /// Spec: WHATWG DOM §4.8 and WHATWG HTML §13.2.6.
    fn set_shadow_inner_html(&mut self, _root: u64, _html: &str) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "the node is not a shadow root".to_owned(),
        ))
    }

    /// The document selection's anchor, or `None` when the selection is empty.
    ///
    /// Spec: Selection API §Selection interface (`anchorNode`, `anchorOffset`)
    /// and §Definition ("anchor"). The default reports an empty selection.
    fn selection_anchor(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        Ok(None)
    }

    /// The document selection's focus, or `None` when the selection is empty.
    ///
    /// Spec: Selection API §Selection interface (`focusNode`, `focusOffset`).
    fn selection_focus(&mut self) -> Result<Option<SelectionPoint>, DomHostError> {
        Ok(None)
    }

    /// The document selection's single range as ordered start and end points.
    ///
    /// Spec: Selection API §Definition: a selection is associated with at most
    /// one range, and `getRangeAt(0)` returns it.
    fn selection_range(
        &mut self,
    ) -> Result<Option<(SelectionPoint, SelectionPoint)>, DomHostError> {
        Ok(None)
    }

    /// Whether the selection's focus precedes its anchor ("backward").
    ///
    /// Spec: Selection API §Definition (direction) and §Selection interface
    /// (`direction`).
    fn selection_is_backwards(&mut self) -> Result<bool, DomHostError> {
        Ok(false)
    }

    /// Replaces the selection with the single range `anchor`..`focus`.
    ///
    /// Spec: Selection API §Selection interface (`setBaseAndExtent`, `collapse`,
    /// `selectAllChildren`). The host validates both points and stores the range
    /// in tree order while remembering the anchor-to-focus direction.
    fn set_selection(
        &mut self,
        anchor: SelectionPoint,
        focus: SelectionPoint,
    ) -> Result<(), DomHostError> {
        let _ = (anchor, focus);
        Err(DomHostError::NotSupported(
            "this host has no document selection".to_owned(),
        ))
    }

    /// Dissociates the selection from its range.
    ///
    /// The opaque handle of the live range backing the selection, if any.
    ///
    /// Selection API §5: `getRangeAt()` returns a live view of that range.
    fn selection_range_handle(&mut self) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// Releases the selection's live range.
    fn release_selection(&mut self) -> Result<(), DomHostError> {
        Ok(())
    }

    /// Spec: Selection API §Selection interface (`removeAllRanges`, `empty`).
    fn clear_selection(&mut self) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no document selection".to_owned(),
        ))
    }

    /// Collapses the selection to its start (`true`) or end (`false`).
    ///
    /// Spec: Selection API §Selection interface (`collapseToStart`,
    /// `collapseToEnd`).
    fn collapse_selection(&mut self, to_start: bool) -> Result<(), DomHostError> {
        let _ = to_start;
        Err(DomHostError::NotSupported(
            "this host has no document selection".to_owned(),
        ))
    }

    /// `Selection.selectAllChildren(node)`: selects the node's contents.
    ///
    /// Spec: Selection API §Selection interface (`selectAllChildren`).
    fn select_all_children(&mut self, node: u64) -> Result<(), DomHostError> {
        let _ = node;
        Err(DomHostError::NotSupported(
            "this host has no document selection".to_owned(),
        ))
    }

    /// `Selection.deleteFromDocument()`: deletes the selected contents.
    ///
    /// Spec: Selection API §Selection interface (`deleteFromDocument`) and
    /// WHATWG DOM §5.6 (`deleteContents`).
    fn delete_selection_contents(&mut self) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "this host has no document selection".to_owned(),
        ))
    }

    /// The selection's stringified range, or `""` when it is empty.
    ///
    /// Spec: Selection API §Selection interface (stringifier).
    fn selection_string(&mut self) -> Result<String, DomHostError> {
        Ok(String::new())
    }

    /// Stringifies an arbitrary ordered range.
    ///
    /// Spec: WHATWG DOM §5.6 (the `Range` stringifier).
    fn range_string(
        &mut self,
        start: SelectionPoint,
        end: SelectionPoint,
    ) -> Result<String, DomHostError> {
        let _ = (start, end);
        Err(DomHostError::NotSupported(
            "this host cannot stringify a range".to_owned(),
        ))
    }

    /// Writes `fill` into the HTML canvas bitmap for `element`.
    ///
    /// Spec: WHATWG HTML, `CanvasRenderingContext2D.fillRect`. A host with no
    /// bitmap reports [`DomHostError::NotSupported`].
    fn canvas_fill_rect(&mut self, element: u64, fill: CanvasFill) -> Result<(), DomHostError> {
        let _ = (element, fill);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Drops the HTML canvas bitmap for `element`.
    ///
    /// Spec: WHATWG HTML, the `canvas` element. Setting `width` or `height`
    /// clears the bitmap. The VM resets `fillStyle` itself.
    fn canvas_clear(&mut self, element: u64) -> Result<(), DomHostError> {
        let _ = element;
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Reads an `sw` by `sh` rectangle at `(sx, sy)` from `element`'s canvas bitmap,
    /// returning `(Some(is_display_p3), rgba)` when painted or `(None, zero_rgba)` when empty.
    ///
    /// # Errors
    /// Reports [`DomHostError::NotSupported`] when the host has no canvas bitmap.
    #[allow(clippy::too_many_arguments)]
    fn canvas_read_pixels(
        &mut self,
        element: u64,
        bitmap_width: u32,
        bitmap_height: u32,
        sx: i64,
        sy: i64,
        sw: u32,
        sh: u32,
    ) -> Result<(Option<bool>, Vec<u8>), DomHostError> {
        let _ = (element, bitmap_width, bitmap_height, sx, sy, sw, sh);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Writes `put.rgba` into `element`'s canvas bitmap.
    ///
    /// # Errors
    /// Reports [`DomHostError::NotSupported`] when the host has no canvas bitmap.
    fn canvas_put_pixels(&mut self, element: u64, put: CanvasPut<'_>) -> Result<(), DomHostError> {
        let _ = (element, put);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Fills a device-space path on `element`'s canvas bitmap.
    ///
    /// # Errors
    /// Reports [`DomHostError::NotSupported`] when the host has no canvas bitmap.
    fn canvas_fill_path(
        &mut self,
        element: u64,
        paint: &CanvasPathPaint<'_>,
    ) -> Result<(), DomHostError> {
        let _ = (element, paint);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Strokes a device-space path on `element`'s canvas bitmap.
    ///
    /// # Errors
    /// Reports [`DomHostError::NotSupported`] when the host has no canvas bitmap.
    fn canvas_stroke_path(
        &mut self,
        element: u64,
        paint: &CanvasPathPaint<'_>,
        stroke: CanvasStroke,
    ) -> Result<(), DomHostError> {
        let _ = (element, paint, stroke);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// Draws `src_element`'s canvas bitmap into `dst_element`'s canvas bitmap.
    ///
    /// # Errors
    /// Reports [`DomHostError::NotSupported`] when the host has no canvas bitmap.
    fn canvas_draw_image(
        &mut self,
        dst_element: u64,
        src_element: u64,
        draw: CanvasDrawImage,
    ) -> Result<(), DomHostError> {
        let _ = (dst_element, src_element, draw);
        Err(DomHostError::NotSupported(
            "this host has no canvas bitmap".to_owned(),
        ))
    }

    /// `Document.elementFromPoint(x, y)`.
    ///
    /// Spec: CSSOM View §5. Coordinates are CSS pixels from the viewport
    /// origin. The default host has no layout, so it reports no hit rather
    /// than inventing a box.
    ///
    /// # Errors
    /// A host that lays out reports a host failure when the fragment tree
    /// cannot be built. The default implementation does not fail.
    fn element_from_point(
        &mut self,
        _document: u64,
        _x: f64,
        _y: f64,
    ) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// `Document.elementsFromPoint(x, y)`.
    ///
    /// Spec: CSSOM View §5. The list is topmost first. The default host has
    /// no layout, so it reports an empty list rather than inventing boxes.
    ///
    /// # Errors
    /// A host that lays out reports a host failure when the fragment tree
    /// cannot be built. The default implementation does not fail.
    fn elements_from_point(
        &mut self,
        _document: u64,
        _x: f64,
        _y: f64,
    ) -> Result<Vec<u64>, DomHostError> {
        Ok(Vec::new())
    }

    /// CSS pixel dimensions of the host viewport for `Window.innerWidth` and
    /// `Window.innerHeight` (CSSOM View §4). A host with no viewport reports
    /// zeroes rather than inventing geometry.
    fn viewport_size(&mut self) -> (f64, f64) {
        (0.0, 0.0)
    }

    /// Spec: CSSOM §7.2. Resolve the element's current marker image.
    ///
    /// # Errors
    /// The style resolver rejected the document or is unavailable.
    fn computed_list_image(&mut self, _element: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported("no style resolver".to_owned()))
    }

    /// Spec: Web Animations 1 §5.4. Sample an effect without mutating inline style.
    ///
    /// # Errors
    /// The target cannot receive animation effects.
    fn set_animated_list_image(
        &mut self,
        _element: u64,
        _value: Option<String>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no animation target".to_owned()))
    }

    /// Spec: Web Animations 1 §5.4. Sample a display effect without mutating inline style.
    ///
    /// # Errors
    /// The target cannot receive animation effects.
    fn set_animated_display(
        &mut self,
        _element: u64,
        _value: Option<String>,
    ) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no animation target".to_owned()))
    }

    /// Live resolved display, CSSOM §7.2. A disconnected element has no declaration.
    ///
    /// # Errors
    /// The style resolver rejected the document or is unavailable.
    fn computed_display(&mut self, _element: u64) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported("no style resolver".to_owned()))
    }

    /// Unscaled HTML offset geometry, CSSOM View §7. A host without layout has no boxes.
    ///
    /// # Errors
    /// The document could not be laid out.
    fn element_offsets(&mut self, _element: u64) -> Result<ElementOffsets, DomHostError> {
        Ok(ElementOffsets::EMPTY)
    }

    /// Border boxes in content order, CSSOM View §6. A host without layout has no boxes.
    ///
    /// # Errors
    /// The document could not be laid out.
    fn client_rects(&mut self, _element: u64) -> Result<Vec<ClientRect>, DomHostError> {
        Ok(Vec::new())
    }

    /// `Element.getBoundingClientRect()`.
    ///
    /// Spec: CSSOM View §6. The default is the empty rect. A zero-area border
    /// box keeps its origin. `display: none` stays [`ClientRect::EMPTY`].
    ///
    /// # Errors
    /// A host that lays out reports a host failure when the fragment tree
    /// cannot be built. The default implementation does not fail.
    fn bounding_client_rect(&mut self, _element: u64) -> Result<ClientRect, DomHostError> {
        Ok(ClientRect::EMPTY)
    }

    /// Detailed untransformed box-model and overflow geometry for CSSOM View §7 and ResizeObserver.
    ///
    /// # Errors
    /// Returns a host error when layout fails.
    fn layout_box_metrics(&mut self, element: u64) -> Result<LayoutBoxMetrics, DomHostError> {
        let border_box = self.bounding_client_rect(element)?;
        let has_box = border_box != ClientRect::EMPTY;
        Ok(LayoutBoxMetrics {
            has_box,
            border_box,
            scroll_width: border_box.width,
            scroll_height: border_box.height,
            ..LayoutBoxMetrics::EMPTY
        })
    }

    /// Records a CSSOM View §7 element scroll offset `(scrollLeft, scrollTop)`
    /// on the backing document so paint shifts the scroll container's contents.
    ///
    /// # Errors
    /// Returns a host error when the document cannot be mutated.
    fn set_element_scroll_offset(
        &mut self,
        _element: u64,
        _x: f64,
        _y: f64,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    /// Computes the intermediate containing-block overflow clip rectangle between `target` and `root`
    /// (`None` for the implicit viewport root), returning `Ok(None)` when `target` is not a
    /// containing-block descendant of `root` (Intersection Observer §3.2.2).
    ///
    /// # Errors
    /// Returns a host error when style or layout resolution fails.
    fn intersection_clip_rect(
        &mut self,
        _root: Option<u64>,
        _target: u64,
    ) -> Result<Option<ClientRect>, DomHostError> {
        Ok(Some(ClientRect {
            x: -1.0e18,
            y: -1.0e18,
            width: 2.0e18,
            height: 2.0e18,
        }))
    }

    /// Resolved CSSOM property value for `Window.getComputedStyle(element, pseudoElt)` (CSSOM §6.5).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no style resolver.
    fn computed_property_value(
        &mut self,
        _element: u64,
        _pseudo: Option<&str>,
        _property: &str,
    ) -> Result<String, DomHostError> {
        Err(DomHostError::NotSupported("no style resolver".to_owned()))
    }

    /// Canonical property names exposed by `Window.getComputedStyle(element, pseudoElt)` (CSSOM §6.5).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no style resolver.
    fn computed_property_names(
        &mut self,
        _element: u64,
        _pseudo: Option<&str>,
    ) -> Result<Vec<String>, DomHostError> {
        Err(DomHostError::NotSupported("no style resolver".to_owned()))
    }

    /// Monotonic revision bumped whenever script or host mutates the DOM tree,
    /// CSSOM/inline styles, scroll offset, or canvas bitmaps (excluding idle
    /// animation-clock advances). Used by embedders to avoid repainting after
    /// no-op `requestAnimationFrame` or `setInterval` callbacks.
    fn dom_mutation_epoch(&self) -> u64 {
        0
    }

    /// Fast revision stamp covering everything that can affect `ResizeObserver`
    /// and `IntersectionObserver` geometry (DOM tree, CSSOM/styles, scroll,
    /// viewport size, and active CSS transitions/animations). Returning `None`
    /// disables revision-based skipping and always evaluates observers.
    fn layout_revision(&self) -> Option<u64> {
        None
    }

    /// Computed CSS Typed OM property value for `Element.prototype.computedStyleMap()`
    /// (CSS Typed OM Level 1 §3).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no style resolver.
    fn typed_om_property_value(
        &mut self,
        _element: u64,
        _property: &str,
    ) -> Result<Option<String>, DomHostError> {
        Err(DomHostError::NotSupported("no style resolver".to_owned()))
    }

    /// `HTMLSlotElement.prototype.assign(...nodes)` (WHATWG HTML §4.12.4).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host does not support manual slot assignment.
    fn assign_slot(&mut self, _slot: u64, _nodes: &[u64]) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported(
            "manual slot assignment not supported".to_owned(),
        ))
    }

    /// `HTMLSlotElement.prototype.assignedNodes({ flatten })` (WHATWG HTML §4.12.4).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host does not support slot queries.
    fn slot_assigned_nodes(
        &mut self,
        _slot: u64,
        _flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "slot distribution not supported".to_owned(),
        ))
    }

    /// `HTMLSlotElement.prototype.assignedElements({ flatten })` (WHATWG HTML §4.12.4).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host does not support slot queries.
    fn slot_assigned_elements(
        &mut self,
        _slot: u64,
        _flatten: bool,
    ) -> Result<Vec<u64>, DomHostError> {
        Err(DomHostError::NotSupported(
            "slot distribution not supported".to_owned(),
        ))
    }

    /// `Element.assignedSlot` / `Text.assignedSlot` (WHATWG DOM §4.2.2):
    /// the slot node this element or text is currently assigned to, or `None`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host does not implement slot distribution.
    fn assigned_slot_node(&mut self, _node: u64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// Active tree-scoped CSS `@keyframes` animation names resolved on `element`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no style resolver.
    fn active_css_animations(&mut self, _element: u64) -> Result<Vec<String>, DomHostError> {
        Ok(Vec::new())
    }

    /// `SVGTextContentElement.prototype.getNumberOfChars()` (SVG 2 §11.15.2).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SVG text shaper.
    fn svg_text_char_count(&mut self, _element: u64) -> Result<u32, DomHostError> {
        Err(DomHostError::NotSupported("no SVG text shaper".to_owned()))
    }

    /// `SVGTextContentElement.prototype.getStartPositionOfChar(index)` (SVG 2 §11.15.2).
    ///
    /// # Errors
    /// Returns `IndexSize` when `index` is out of bounds or `NotSupported` without a shaper.
    fn svg_text_char_start_pos(
        &mut self,
        _element: u64,
        _index: u32,
    ) -> Result<(f64, f64), DomHostError> {
        Err(DomHostError::NotSupported("no SVG text shaper".to_owned()))
    }

    /// Updates pointer coordinates for CSS `:hover` hit-testing.
    ///
    /// Returns the previous and current unretargeted hover targets so the VM
    /// can dispatch the corresponding UI events in order.
    ///
    /// # Errors
    /// Returns a host error if layout fails.
    fn set_pointer_position(
        &mut self,
        _x: f64,
        _y: f64,
    ) -> Result<(Option<u64>, Option<u64>), DomHostError> {
        Ok((None, None))
    }

    /// `CSS.supports(conditionText)` (CSS Conditional Rules 3 §7.1).
    fn css_supports_condition(&mut self, condition: &str) -> bool {
        let tokens = ae_css::parser::parse_component_values_str(condition);
        ae_css::conditional::parse_supports_condition(&tokens).is_ok()
    }

    /// `CSS.supports(property, value)` (CSS Conditional Rules 3 §7.1).
    fn css_supports_declaration(&mut self, property: &str, value: &str) -> bool {
        let prop_tokens = ae_css::parser::parse_component_values_str(property);
        if !matches!(
            prop_tokens.as_slice(),
            [ae_css::parser::ComponentValue::PreservedToken(
                ae_css::tokenizer::Token::Ident(_)
            )]
        ) {
            return false;
        }
        let source = format!("{property}: {value}");
        ae_css::parser::parse_declaration_list(&source).len() == 1
    }

    /// Whether `property` (canonical ASCII-lowercase CSS property name) is a
    /// supported CSS property exposed on `CSSStyleDeclaration` (CSSOM §6.7.2).
    fn css_property_is_supported(&mut self, _property: &str) -> bool {
        false
    }

    /// `Window.matchMedia(query)` (CSSOM View §4.2): returns `(serialized_media, matches)`.
    fn media_query_matches(&mut self, query: &str) -> (String, bool) {
        let tokens = ae_css::parser::parse_component_values_str(query);
        let parsed = ae_css::media::parse_media_query_list(&tokens);
        let env = ae_css::media::MediaEnvironment::default();
        (query.trim().to_owned(), parsed.matches(&env))
    }

    /// Current CSS source text of a DOM-owned `<style>` or `<link rel=stylesheet>` sheet,
    /// including any active CSSOM rule mutations (`insertRule`, `deleteRule`, `style` edits).
    ///
    /// # Errors
    /// Returns a host error if `owner` cannot be inspected.
    fn style_sheet_css_text(&mut self, _owner: u64) -> Result<Option<String>, DomHostError> {
        Ok(None)
    }

    /// Replaces the effective CSSOM stylesheet text of a DOM-owned sheet (`owner`),
    /// leaving DOM text children untouched per CSSOM §6.4.
    ///
    /// # Errors
    /// Returns a host error if `owner` is not a valid sheet owner.
    fn set_style_sheet_css_text(
        &mut self,
        _owner: u64,
        _css_text: &str,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    /// Replaces `Document.adoptedStyleSheets` or `ShadowRoot.adoptedStyleSheets`
    /// with the active (non-disabled) CSS text of each adopted `CSSStyleSheet`.
    ///
    /// # Errors
    /// Returns a host error if `root` is not a `Document` or `ShadowRoot`.
    fn set_adopted_style_sheets(
        &mut self,
        _root: u64,
        _sheets: Vec<String>,
    ) -> Result<(), DomHostError> {
        Ok(())
    }

    /// Drains connected HTML `<link rel="stylesheet">` handles whose linked
    /// resource fetch was triggered by a DOM insertion or attribute mutation
    /// and must be queued as an asynchronous event-loop task.
    ///
    /// Spec: WHATWG HTML §4.2.4 & §4.2.4.11.
    fn take_pending_stylesheet_links(&mut self) -> Vec<u64> {
        Vec::new()
    }

    /// Fetches and validates a dynamically connected `<link rel="stylesheet">`
    /// element when its queued networking task runs.
    ///
    /// Spec: WHATWG HTML §4.2.4.11 ("Link type `stylesheet`").
    ///
    /// # Errors
    /// Returns a host error if the DOM cannot be inspected.
    fn load_linked_stylesheet(
        &mut self,
        _handle: u64,
    ) -> Result<LinkedStylesheetOutcome, DomHostError> {
        Ok(LinkedStylesheetOutcome::Skip)
    }

    /// Fast O(1) lookup for the first HTML `<base href>` attribute in `document`
    /// (WHATWG HTML §2.5.1.2). Returning `Ok(None)` signals that the host does
    /// not provide a cached lookup and the VM should fall back to scanning
    /// `getElementsByTagName("base")`; `Ok(Some(href))` returns the exact raw
    /// `href` value (or `None` when no `<base href>` exists).
    ///
    /// # Errors
    /// Returns a host error if `document` cannot be inspected.
    fn document_base_href(
        &mut self,
        _document: u64,
    ) -> Result<Option<Option<String>>, DomHostError> {
        Ok(None)
    }
}

/// Small cage for tests. Two nursery chunks hold the expanded intrinsic surface;
/// the reservation still clears the guard page.
#[cfg(test)]
fn test_config() -> ae_gc::GcConfig {
    ae_gc::GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    /// ShadowRealm bootstraps a full second intrinsic set inside the heap, so
    /// its tests need more than the small shared test cage.
    fn shadow_realm_realm() -> Result<Realm, VmError> {
        Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 256 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 4 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn string_constant_cache_stays_rooted_across_gc_and_eval_links() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Load string literals, allocate enough garbage inside the same
        // interpreter epoch to trigger moving minor collections, then reload
        // the literals and use them as property keys and eval-linked constants.
        let source = "var seen = []; var table = {alpha: 1, beta: 2};
             var literal = 'cache-sentinel-alpha';
             for (var i = 0; i < 14000; i++) {
               var prop = (i % 2 === 0) ? 'alpha' : 'beta';
               var text = literal + ':' + prop + ':' + table[prop] + ':' + i;
               var garbage = { a: 'g' + i, b: [i, i + 1], c: { d: 'x' + i } };
               if (i === 0 || i === 7000 || i === 13999) seen.push(text);
             }
             var linked = eval(\"'cache-sentinel-alpha' + ':' + 'alpha'.length\");
             'literal=' + literal + '|prop=' + table['alpha'] + '|seen=' + seen.join(',') +
             '|linked=' + linked + '|slice=' + 'cache-sentinel-alpha'.slice(0, 5) +
             '|eq=' + (literal === 'cache-sentinel-alpha')";
        let value = eval(&mut realm, source)?;
        assert_eq!(
            value,
            "literal=cache-sentinel-alpha|prop=1|\
             seen=cache-sentinel-alpha:alpha:1:0,cache-sentinel-alpha:alpha:1:7000,cache-sentinel-alpha:beta:2:13999|\
             linked=cache-sentinel-alpha:5|slice=cache|eq=true"
        );
        assert!(
            realm.heap_stats().minor_collections > 0,
            "guarding script must scavenge the nursery while constant cells are cached"
        );
        Ok(())
    }

    #[test]
    fn module_import_is_a_live_binding() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/a.js".to_owned(),
                    "import { x, inc } from './b.js'; inc(); x".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "export let x = 1; export function inc() { x = 2; }".to_owned(),
                ),
            ],
            "/a.js",
        )?;
        assert_eq!(value.value, "2");
        let leaked = eval(&mut realm, "typeof x")?;
        assert_eq!(leaked, "undefined");
        Ok(())
    }

    #[test]
    fn module_namespace_keeps_live_exports_across_evaluation_and_restore() -> Result<(), VmError> {
        let mut original = realm()?;
        original.eval_modules(
            &[
                ("/entry.js".into(), "import * as ns from './exports.js'; globalThis.saved = ns;".into()),
                ("/exports.js".into(), "export { count, bump } from './counter.js'; export * as counter from './counter.js';".into()),
                ("/counter.js".into(), "export let count = 1; export function bump() { return ++count; } export function meta() { return import.meta; } export * as parent from './exports.js';".into()),
            ],
            "/entry.js",
        )?;
        let image = original.snapshot()?;
        let mut copy = realm()?;
        copy.restore(&image)?;
        for vm in [&mut original, &mut copy] {
            vm.collect_minor()?;
            assert_eq!(eval(vm, "saved.counter.parent === saved")?, "true");
            assert_eq!(eval(vm, "saved.counter.meta().url")?, "/counter.js");
            assert_eq!(eval(vm, "saved.bump() + saved.counter.count")?, "4");
            assert_eq!(eval(vm, "Object.keys(saved).join()")?, "bump,count,counter");
            assert_eq!(
                eval(vm, "Object.getOwnPropertyDescriptor(saved, 'count').value")?,
                "2"
            );
        }
        Ok(())
    }

    #[test]
    fn derived_arrows_share_one_this_binding_per_invocation() -> Result<(), VmError> {
        let mut vm = realm()?;
        eval(
            &mut vm,
            r#"
            let get, init;
            class Base {}
            class Derived extends Base {
                field = 42;
                constructor(escape) {
                    const previous = get;
                    get = () => this;
                    init = () => eval("super()");
                    if (escape) return {};
                    thisBeforeSuper = previous();
                    super();
                }
            }
            let thisBeforeSuper;
            new Derived(true);
            const first = get;
        "#,
        )?;
        let image = vm.snapshot()?;
        vm.restore(&image)?;
        vm.collect_minor()?;
        assert_eq!(
            eval(&mut vm, "try { first() } catch (e) { e.name }")?,
            "ReferenceError"
        );
        assert_eq!(eval(&mut vm, "init().field")?, "42");
        assert_eq!(
            eval(&mut vm, "try { init() } catch (e) { e.name }")?,
            "ReferenceError"
        );
        assert_eq!(
            eval(
                &mut vm,
                "const second = new Derived(false); first() === thisBeforeSuper && get() === second && first() !== get()"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn array_from_async_constructs_this_and_closes_on_define_failure() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var closed = false, rejected = false;
             function C() { Object.defineProperty(this, 0, { value: 0, configurable: false, writable: true, enumerable: true }); }
             var it = {
               next() { return { value: 1, done: false }; },
               return() { closed = true; return { done: true }; },
               [Symbol.iterator]() { return this; }
             };
             Array.fromAsync.call(C, it).then(null, function(e) { rejected = e instanceof TypeError; });",
        )?;
        let value = eval(&mut realm, "closed + ',' + rejected")?;
        assert_eq!(value, "true,true");

        eval(
            &mut realm,
            "var calls = [], shaped;
             function C(len) { calls.push(len); }
             Array.fromAsync.call(C, { length: 2, 0: 1, 1: 2 }).then(function(a) {
               shaped = a.length + ':' + a[0] + a[1] + ':' + calls[0];
             });",
        )?;
        let value = eval(&mut realm, "shaped")?;
        assert_eq!(value, "2:12:2");

        eval(
            &mut realm,
            "var prom = Promise.resolve(7), kept = false;
             var input = {
               [Symbol.asyncIterator]() {
                 var i = 0;
                 return { next() { return Promise.resolve(i++ ? { done: true } : { value: prom, done: false }); } };
               }
             };
             Array.fromAsync(input).then(function(a) { kept = a[0] === prom; });",
        )?;
        let value = eval(&mut realm, "kept")?;
        assert_eq!(value, "true");
        Ok(())
    }

    #[test]
    fn array_species_and_slice_splice_handle_extended_lengths() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var mapped = 0, range = false;
             var proxy = new Proxy([], {
               get(t, k) { return k === 'length' ? Math.pow(2, 32) : t[k]; }
             });
             try {
               Array.prototype.map.call(proxy, function () { mapped++; });
             } catch (e) {
               range = e instanceof RangeError;
             }
             range + ',' + mapped",
        )?;
        assert_eq!(value, "true,0");

        let value = eval(
            &mut realm,
            "var source = { '9007199254740989': 'a', '9007199254740990': 'b', length: Math.pow(2, 53) + 2 };
             var cut = Array.prototype.slice.call(source, 9007199254740989);
             [cut.length, cut[0], cut[1]].join(',')",
        )?;
        assert_eq!(value, "2,a,b");

        let value = eval(
            &mut realm,
            "var source = { '9007199254740987': 'x', '9007199254740988': 'y', length: Math.pow(2, 53) + 2 };
             var removed = Array.prototype.splice.call(source, 9007199254740987, 1);
             [removed.length, removed[0], source.length, source['9007199254740987']].join(',')",
        )?;
        assert_eq!(value, "1,x,9007199254740990,y");

        let value = eval(
            &mut realm,
            "var source = { '9007199254740989': 'a', '9007199254740990': 'b', length: Math.pow(2, 53) + 20 };
             var copy = Array.prototype.toSpliced.call(source, 0, Math.pow(2, 53) - 3);
             [copy.length, copy[0], copy[1]].join(',')",
        )?;
        assert_eq!(value, "2,a,b");

        let value = eval(
            &mut realm,
            "var order = [];
             var source = { length: 3, get 0() { order.push(0); }, get 1() { order.push(1); }, get 2() { order.push(2); } };
             Array.prototype.toReversed.call(source);
             order.join(',')",
        )?;
        assert_eq!(value, "2,1,0");

        let value = eval(
            &mut realm,
            "var source = { 0: 'a', 1: 'b', get 2() { throw new Error('discarded'); }, 3: 'c', length: 4 };
             Array.prototype.toSpliced.call(source, 2, 1).join(',')",
        )?;
        assert_eq!(value, "a,b,c");

        let value = eval(
            &mut realm,
            "var array = ['first', 'second'];
             Object.defineProperty(array, 0, { get: function () { array.length = 0; return 'first'; } });
             array.reverse();
             [(0 in array), (1 in array), array[1]].join(',')",
        )?;
        assert_eq!(value, "false,true,first");

        let value = eval(
            &mut realm,
            "var source = { 0: 'a', 1: 'b', '9007199254740990': 'c', '9007199254740991': 'd', length: Infinity };
             [].includes.call(source, 'c', 9007199254740990) + ',' + [].includes.call(source, 'd', 9007199254740990)",
        )?;
        assert_eq!(value, "true,false");

        let value = eval(
            &mut realm,
            "var source = { length: Math.pow(2, 53) - 1 }, thrown = false;
             try { Array.prototype.unshift.call(source, null); } catch (e) { thrown = e instanceof TypeError; }
             thrown",
        )?;
        assert_eq!(value, "true");

        let value = eval(
            &mut realm,
            "var buffer = new ArrayBuffer(4, { maxByteLength: 8 });
             var view = new Int32Array(buffer, 0, 1);
             var iterator = Array.prototype.values.call(view);
             buffer.resize(0);
             var caught = false;
             try { iterator.next(); } catch (e) { caught = e instanceof TypeError; }
             caught",
        )?;
        assert_eq!(value, "true");

        let value = eval(
            &mut realm,
            "var growing = [1, 2, 3];
             var separator = { toString: function () { growing.push(4); return ','; } };
             growing.join(separator)",
        )?;
        assert_eq!(value, "1,2,3");

        let value = eval(
            &mut realm,
            "var unscopables = Array.prototype[Symbol.unscopables];
             var descriptor = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.unscopables);
             [descriptor.writable, descriptor.enumerable, descriptor.configurable,
              Object.prototype.hasOwnProperty.call(unscopables, 'with')].join(',')",
        )?;
        assert_eq!(value, "false,false,true,false");
        Ok(())
    }

    #[test]
    fn string_wrapper_indexing_keeps_utf16_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var text = new String('a\\u{1F4A9}');
             [text[1].charCodeAt(0), text[2].charCodeAt(0)].join(',')",
        )?;
        assert_eq!(value, "55357,56489");
        Ok(())
    }

    #[test]
    fn string_concat_keeps_lone_surrogate_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var text = '\\uD800' + '\\uDCA9'; text.length + ',' + text.charCodeAt(0) + ',' + text.charCodeAt(1)",
        )?;
        assert_eq!(value, "2,55296,56489");
        Ok(())
    }

    #[test]
    fn from_code_point_keeps_lone_surrogate_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "String.fromCodePoint(0xD800).charCodeAt(0) + ',' + String.fromCodePoint(0x1F4A9).length",
        )?;
        assert_eq!(value, "55296,2");
        Ok(())
    }

    #[test]
    fn json_stringify_escapes_lone_surrogates() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(&mut realm, r#"JSON.stringify("\uD834")"#)?;
        assert_eq!(value, r#""\ud834""#);
        Ok(())
    }

    #[test]
    fn async_iterator_async_dispose_awaits_return() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var done = false, value;
             var proto = Object.getPrototypeOf(Object.getPrototypeOf((async function* () {})()));
             proto[Symbol.asyncDispose].call({
               return: function () { return Promise.resolve(7); }
             }).then(function (v) { done = true; value = v; });
             var thrown = false;
             proto[Symbol.asyncDispose].call({ return: 1 }).then(null, function (e) {
               thrown = e instanceof TypeError;
             });",
        )?;
        let value = eval(&mut realm, "[done, value, thrown].join(',')")?;
        assert_eq!(value, "true,7,true");
        Ok(())
    }

    #[test]
    fn atomics_wait_async_reports_not_equal_and_timed_out() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var buffer = new SharedArrayBuffer(4), view = new Int32Array(buffer);
             var mismatch = Atomics.waitAsync(view, 0, 1, 0);
             Atomics.store(view, 0, 1);
             var timeout = Atomics.waitAsync(view, 0, 1, 0);
             var thrown = false;
             try { Atomics.wait(view, 0, 1, 10); } catch (e) { thrown = e instanceof TypeError; }
             var zero = Atomics.wait(view, 0, 1, 0);
             [mismatch.async, mismatch.value, timeout.async, timeout.value, thrown, zero].join(',')",
        )?;
        assert_eq!(value, "false,not-equal,false,timed-out,true,timed-out");
        Ok(())
    }

    #[test]
    fn locale_compare_treats_canonically_equivalent_strings_as_equal() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "[ 'o\\u0308'.localeCompare('ö'), '\\u1111\\u1171\\u11b6'.localeCompare('퓛') ].join(',')",
        )?;
        assert_eq!(value, "0,0");
        Ok(())
    }

    #[test]
    fn string_at_and_char_at_keep_lone_surrogate_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var s = '12\\ud80034'; [s.at(2).charCodeAt(0), s.charAt(2).charCodeAt(0)].join(',')",
        )?;
        assert_eq!(value, "55296,55296");
        Ok(())
    }

    #[test]
    fn for_of_string_yields_lone_surrogates_by_code_unit() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var out = []; for (var c of 'a\\ud801b') out.push(c.charCodeAt(0)); out.join(',')",
        )?;
        assert_eq!(value, "97,55297,98");
        Ok(())
    }

    #[test]
    fn string_normalize_covers_all_four_forms() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var s = '\\u1E9B\\u0323';
             [s.normalize('NFC'), s.normalize('NFD'), s.normalize('NFKC'), s.normalize('NFKD')]
               .map(function (text) {
                 return Array.prototype.map.call(text, function (ch) {
                   return ch.charCodeAt(0).toString(16);
                 }).join(' ');
               }).join('|')",
        )?;
        assert_eq!(value, "1e9b 323|17f 323 307|1e69|73 323 307");
        let value = eval(
            &mut realm,
            "var s = '\\u00C5\\u2ADC\\u0958\\u2126\\u0344';
             s.normalize() === '\\xC5\\u2ADD\\u0338\\u0915\\u093C\\u03A9\\u0308\\u0301' &&
               s.normalize(undefined) === s.normalize('NFC')",
        )?;
        assert_eq!(value, "true");
        Ok(())
    }

    #[test]
    fn string_normalize_rejects_invalid_forms_with_range_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var results = ['nfc', 'NFC1', 'bar', null, 'NFKC '].map(function (form) {
               try { 'a'.normalize(form); return 'no throw'; }
               catch (e) { return e instanceof RangeError ? 'range' : 'other'; }
             });
             results.join(',')",
        )?;
        assert_eq!(value, "range,range,range,range,range");
        Ok(())
    }

    #[test]
    fn string_normalize_coerces_this_then_form_and_propagates_abrupt() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var order = [];
             var receiver = { toString: function () { order.push('this'); return 'a'; } };
             var form = { toString: function () { order.push('form'); return 'NFC'; } };
             String.prototype.normalize.call(receiver, form);
             var abrupt = false;
             try {
               'a'.normalize({ toString: function () { throw new SyntaxError('boom'); } });
             } catch (e) { abrupt = e instanceof SyntaxError; }
             var symbol = false;
             try { 'a'.normalize(Symbol('form')); } catch (e) { symbol = e instanceof TypeError; }
             [order.join(','), abrupt, symbol].join('|')",
        )?;
        assert_eq!(value, "this,form|true|true");
        Ok(())
    }

    #[test]
    fn string_normalize_keeps_lone_surrogates() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var s = 'a\\uD800e\\u0301';
             var nfc = s.normalize('NFC');
             var nfd = s.normalize('NFD');
             var units = function (text) {
               return Array.prototype.map.call(text, function (ch) {
                 return ch.charCodeAt(0);
               }).join(',');
             };
             [units(nfc), units(nfd)].join('|')",
        )?;
        assert_eq!(value, "97,55296,233|97,55296,101,769");
        Ok(())
    }

    #[test]
    fn string_normalize_property_shape() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            "var d = Object.getOwnPropertyDescriptor(String.prototype, 'normalize');
             [typeof String.prototype.normalize, d.writable, d.enumerable, d.configurable,
              String.prototype.normalize.length, String.prototype.normalize.name,
              String.prototype.normalize.prototype === undefined].join(',')",
        )?;
        assert_eq!(value, "function,true,false,true,0,normalize,true");
        Ok(())
    }

    #[test]
    fn star_reexport_of_one_binding_is_not_ambiguous() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "export * from './via.js'; export * from './re.js'; import { foo } from './entry.js'; foo"
                        .to_owned(),
                ),
                (
                    "/via.js".to_owned(),
                    "export { foo } from './origin.js';".to_owned(),
                ),
                (
                    "/re.js".to_owned(),
                    "import { foo } from './origin.js'; export { foo };".to_owned(),
                ),
                (
                    "/origin.js".to_owned(),
                    "export const foo = 2;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "2");
        Ok(())
    }

    #[test]
    fn namespace_omits_an_ambiguous_star_export() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import * as ns from './ns.js'; ('first' in ns)+':'+('second' in ns)+':'+('both' in ns)"
                        .to_owned(),
                ),
                (
                    "/ns.js".to_owned(),
                    "export * from './a.js'; export * from './b.js';".to_owned(),
                ),
                (
                    "/a.js".to_owned(),
                    "export var first = null; export var both = null;".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "export var second = null; export var both = null;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:true:false");
        Ok(())
    }

    #[test]
    fn requested_modules_evaluate_in_source_order() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import './a.js'; export {} from './b.js'; import './c.js'; Function('return this;')().order"
                        .to_owned(),
                ),
                (
                    "/a.js".to_owned(),
                    "Function('return this;')().order = 'a';".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "Function('return this;')().order += 'b';".to_owned(),
                ),
                (
                    "/c.js".to_owned(),
                    "Function('return this;')().order += 'c';".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "abc");
        Ok(())
    }

    #[test]
    fn duplicate_export_star_as_default_is_a_syntax_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        let err = match realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "var x; export default x; export * as default from './missing.js';".to_owned(),
            )],
            "/a.js",
        ) {
            Err(err) => err,
            Ok(value) => {
                return Err(VmError::Host(format!(
                    "expected a syntax error, got {}",
                    value.value
                )));
            }
        };
        match err {
            VmError::Compile(message) | VmError::Syntax(message) => {
                assert!(message.contains("duplicate export"));
            }
            other => {
                return Err(VmError::Host(format!(
                    "expected a syntax error, got {other}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn dynamic_import_evaluates_once_and_reuses_the_namespace() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/a.js");
        realm.set_module_loader(|id| match id {
            "/b.js" => Ok("globalThis.loads = (globalThis.loads || 0) + 1; export const value = globalThis.loads;".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "const first = await import('./b.js'); const second = await import('./b.js'); first.value + ':' + second.value + ':' + (first === second)".to_owned(),
            )],
            "/a.js",
        )?;
        assert_eq!(value.value, "1:1:true");
        Ok(())
    }

    #[test]
    fn module_namespace_exposes_string_and_index_export_names() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import * as ns from './m.js'; ns['ok'] + ':' + ns[0]".to_owned(),
                ),
                (
                    "/m.js".to_owned(),
                    "export const value = 3; export { value as 'ok', value as '0' };".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "3:3");
        Ok(())
    }

    #[test]
    fn import_attributes_do_not_change_evaluation() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/a.js".to_owned(),
                    "import x from './b.js' with {}; x".to_owned(),
                ),
                ("/b.js".to_owned(), "export default 262.1".to_owned()),
            ],
            "/a.js",
        )?;
        assert_eq!(value.value, "262.1");
        Ok(())
    }

    #[test]
    fn source_phase_reexport_is_an_abstract_module_source() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.install_test262_host()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import { x } from './re.js'; import * as ns from './re.js'; (x instanceof $262.AbstractModuleSource) + ':' + (ns.x === x)".to_owned(),
                ),
                (
                    "/re.js".to_owned(),
                    "import source x from '<module source>'; export { x };".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:true");
        Ok(())
    }

    #[test]
    fn import_source_call_returns_the_module_source() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.install_test262_host()?;
        let value = realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "const src = await import.source('<module source>'); src instanceof $262.AbstractModuleSource".to_owned(),
            )],
            "/a.js",
        )?;
        assert_eq!(value.value, "true");
        Ok(())
    }

    #[test]
    fn import_options_reject_a_primitive() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/a.js");
        realm.set_module_loader(|id| match id {
            "/b.js" => Ok("export default 1".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "let name = ''; try { await import('./b.js', 1); name = 'ok'; } catch (e) { name = e.name; } name".to_owned(),
            )],
            "/a.js",
        )?;
        assert_eq!(value.value, "TypeError");
        Ok(())
    }

    #[test]
    fn import_defer_evaluates_on_namespace_get() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "globalThis.evaluations = []; import defer * as ns from './dep.js'; let text = ''; try { text = globalThis.evaluations.length + ':' + ns.exported + ':' + globalThis.evaluations.join(','); } catch (e) { text = e.name + ':' + e.message; } text".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "globalThis.evaluations.push('dep'); export let exported = 3;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "0:3:dep");
        Ok(())
    }

    #[test]
    fn import_defer_evaluation_keeps_the_callers_argument_mark() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "globalThis.evaluations = []; import defer * as ns from './dep.js'; function check(value) { return value; } check(ns.exported) + ':' + globalThis.evaluations.join(',')".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "globalThis.evaluations.push('dep'); export const exported = 3;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "3:dep");
        Ok(())
    }

    #[test]
    fn import_defer_namespace_get_walks_the_prototype() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "globalThis.evaluations = []; import defer * as ns from './dep.js'; const obj = Object.create(ns); const has = 'exported' in obj; const via = obj.exported; const child = { read(key) { return super[key]; } }; Object.setPrototypeOf(child, ns); const supered = child.read('exported'); globalThis.evaluations.join(',') + ':' + has + ':' + via + ':' + supered".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "globalThis.evaluations.push('dep'); export let exported = 3;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "dep:true:3:3");
        Ok(())
    }

    #[test]
    fn import_defer_reexport_keeps_the_deferred_namespace() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import defer * as direct from './dep.js'; import { ns } from './re.js'; const nested = direct.nested; nested.foo; (direct === ns) + ':' + nested[Symbol.toStringTag] + ':' + ns[Symbol.toStringTag] + ':' + globalThis.evaluations.join(',')".to_owned(),
                ),
                (
                    "/re.js".to_owned(),
                    "globalThis.evaluations = []; import defer * as ns from './dep.js'; globalThis.evaluations.push('re'); export { ns };".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "import defer * as nested from './leaf.js'; globalThis.evaluations.push('dep'); export { nested }; export const foo = 42;".to_owned(),
                ),
                (
                    "/leaf.js".to_owned(),
                    "globalThis.evaluations.push('leaf'); export const foo = 1;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        // `re` evaluates because it is eager. `dep` evaluates when `nested`
        // is read. `leaf` evaluates on the deferred namespace's property.
        assert_eq!(
            value.value,
            "true:Deferred Module:Deferred Module:re,dep,leaf"
        );
        Ok(())
    }

    #[test]
    fn import_defer_private_brand_does_not_evaluate() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "globalThis.evaluations = []; import defer * as ns from './dep.js'; class Marker extends function (x) { return x } { #mark = 'bar'; static access(obj) { return #mark in obj; } } let thrown = false; try { new Marker(ns); } catch (e) { thrown = e instanceof TypeError; } thrown + ':' + Marker.access(ns) + ':' + globalThis.evaluations.length".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "globalThis.evaluations.push('dep'); export const exported = 1;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:false:0");
        Ok(())
    }

    #[test]
    fn import_defer_rethrows_the_same_evaluation_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/entry.js");
        realm.set_module_loader(|id| match id {
            "/throws.js" => Ok("throw { someError: 'the error' };".to_owned()),
            "/re.js" => Ok("import defer * as ns from './throws.js'; export { ns };".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "let err1; try { await import('./throws.js'); } catch (e) { err1 = e; } const { ns } = await import('./re.js'); let err2; try { ns.foo; } catch (e) { err2 = e; } (err1 === err2) + ':' + err1.someError".to_owned(),
            )],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:the error");
        Ok(())
    }

    #[test]
    fn json_module_default_is_one_parsed_object() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import first from './data.json' with { type: 'json' }; import { default as second } from './data.json' with { type: 'json' }; import * as ns from './data.json' with { type: 'json' }; (first === second) + ':' + (ns.default === first) + ':' + Object.getOwnPropertyNames(ns).length + ':' + first.test262 + ':' + first.number + ':' + Object.isExtensible(first) + ':' + (Object.getPrototypeOf(first) === Object.prototype)".to_owned(),
                ),
                (
                    "/data.json".to_owned(),
                    " \r\t{\"test262\":\"JSON module\",\"number\":42}\r\t ".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:true:1:JSON module:42:true:true");
        Ok(())
    }

    #[test]
    fn json_module_parses_each_json_value() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import n from './n.json' with { type: 'json' }; import b from './b.json' with { type: 'json' }; import s from './s.json' with { type: 'json' }; import z from './z.json' with { type: 'json' }; import a from './a.json' with { type: 'json' }; (n === -1.2345) + ':' + b + ':' + s + ':' + String(z) + ':' + Array.isArray(a) + ':' + (Object.getPrototypeOf(a) === Array.prototype) + ':' + a.length + ':' + (a.extra = 1)".to_owned(),
                ),
                ("/n.json".to_owned(), "-1234.500e-003".to_owned()),
                ("/b.json".to_owned(), "true".to_owned()),
                ("/s.json".to_owned(), "\"a string value\"".to_owned()),
                ("/z.json".to_owned(), "null".to_owned()),
                (
                    "/a.json".to_owned(),
                    "[-1.2345,true,\"a string value\",null,{},[]]".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:true:a string value:null:true:true:6:1");
        Ok(())
    }

    #[test]
    fn json_module_deferred_namespace_reads_default_after_the_tag() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import defer * as ns from './data.json' with { type: 'json' }; const tag = ns[Symbol.toStringTag]; const value = ns.default; tag + ':' + value.test262 + ':' + value.number".to_owned(),
                ),
                (
                    "/data.json".to_owned(),
                    "{\"test262\":\"JSON module\",\"number\":42}".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "Deferred Module:JSON module:42");
        Ok(())
    }

    #[test]
    fn json_module_dynamic_import_reuses_the_parsed_value() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/entry.js");
        realm.set_module_loader(|id| match id {
            "/data.json" => Ok("{\"n\":1}".to_owned()),
            "/only.json" => Ok("262".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import value from './data.json' with { type: 'json' }; const again = await import('./data.json', { with: { type: 'json' } }); const only = await import('./only.json', { with: { type: 'json' } }); (again.default === value) + ':' + value.n + ':' + only.default".to_owned(),
                ),
                ("/data.json".to_owned(), "{\"n\":1}".to_owned()),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:1:262");
        Ok(())
    }

    #[test]
    fn text_module_default_is_the_source_text() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import value from './note.txt' with { type: 'text' }; import empty from './empty.txt' with { type: 'text' }; import code from './bad.js' with { type: 'text' }; import * as ns from './note.txt' with { type: 'text' }; (value === 'a string value') + ':' + empty.length + ':' + code.includes('invalid') + ':' + (ns.default === value) + ':' + Object.getOwnPropertyNames(ns).length".to_owned(),
                ),
                ("/note.txt".to_owned(), "a string value".to_owned()),
                ("/empty.txt".to_owned(), String::new()),
                ("/bad.js".to_owned(), "invalid { javascript".to_owned()),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:0:true:true:1");
        Ok(())
    }

    #[test]
    fn text_module_can_import_its_own_source() -> Result<(), VmError> {
        let mut realm = realm()?;
        let source = "import value from './entry.js' with { type: 'text' }; typeof value + ':' + value.startsWith('import value')";
        let value =
            realm.eval_modules(&[("/entry.js".to_owned(), source.to_owned())], "/entry.js")?;
        assert_eq!(value.value, "string:true");
        Ok(())
    }

    #[test]
    fn text_module_dynamic_import_returns_the_source() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/entry.js");
        realm.set_module_loader(|id| match id {
            "/note.txt" => Ok("a string value".to_owned()),
            "/only.txt" => Ok("262".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import value from './note.txt' with { type: 'text' }; const again = await import('./note.txt', { with: { type: 'text' } }); const only = await import('./only.txt', { with: { type: 'text' } }); (again.default === value) + ':' + only.default".to_owned(),
                ),
                ("/note.txt".to_owned(), "a string value".to_owned()),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:262");
        Ok(())
    }

    #[test]
    fn bytes_module_default_is_an_immutable_uint8_array() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_module_byte_loader(|id| match id {
            "/data.bin" => Ok(vec![0, 1, 2, 255]),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "import value from './data.bin' with { type: 'bytes' }; import * as ns from './data.bin' with { type: 'bytes' }; (value instanceof Uint8Array) + ':' + value.length + ':' + value.buffer.byteLength + ':' + value.buffer.immutable + ':' + Array.from(value).join(',') + ':' + (value.buffer instanceof ArrayBuffer) + ':' + (ns.default === value) + ':' + Object.getOwnPropertyNames(ns).length".to_owned(),
            )],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:4:4:true:0,1,2,255:true:true:1");
        Ok(())
    }

    #[test]
    fn bytes_module_buffer_rejects_resize_and_transfer() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_module_byte_loader(|id| match id {
            "/data.bin" => Ok(vec![1, 2, 3]),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "import value from './data.bin' with { type: 'bytes' }; let resized = '', transferred = '', sliced = ''; try { value.buffer.resize(0); } catch (e) { resized = e.name; } try { value.buffer.transfer(); } catch (e) { transferred = e.name; } try { value.buffer.sliceToImmutable(0, 1).byteLength; } catch (e) { sliced = e.name; } resized + ':' + transferred + ':' + sliced + ':' + value.length".to_owned(),
            )],
            "/entry.js",
        )?;
        assert_eq!(value.value, "TypeError:TypeError::3");
        Ok(())
    }

    #[test]
    fn bytes_module_is_distinct_from_the_source_module_of_one_specifier() -> Result<(), VmError> {
        let source = "export default 1;";
        let mut realm = realm()?;
        realm.set_module_byte_loader(|id| match id {
            "/m.js" => Ok(source.as_bytes().to_vec()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import raw from './m.js' with { type: 'bytes' }; import code from './m.js'; (raw instanceof Uint8Array) + ':' + raw.length + ':' + code".to_owned(),
                ),
                ("/m.js".to_owned(), source.to_owned()),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, format!("true:{}:1", source.len()));
        Ok(())
    }

    #[test]
    fn bytes_module_without_a_byte_loader_is_a_resolution_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        let result = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "import value from './data.bin' with { type: 'bytes' }; value".to_owned(),
            )],
            "/entry.js",
        );
        assert!(
            matches!(&result, Err(VmError::Resolution(message)) if message.contains("byte loader")),
            "{result:?}"
        );
        Ok(())
    }

    #[test]
    fn bytes_module_dynamic_import_reuses_the_same_view() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_script_referrer("/entry.js");
        realm.set_module_byte_loader(|id| match id {
            "/data.bin" => Ok(vec![7, 8]),
            "/only.bin" => Ok(vec![42]),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "import value from './data.bin' with { type: 'bytes' }; const again = await import('./data.bin', { with: { type: 'bytes' } }); const only = await import('./only.bin', { with: { type: 'bytes' } }); (again.default === value) + ':' + again.default.length + ':' + only.default[0]".to_owned(),
            )],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:2:42");
        Ok(())
    }

    #[test]
    fn bytes_module_exports_only_default() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_module_byte_loader(|id| match id {
            "/data.bin" => Ok(vec![0]),
            other => Err(format!("missing module {other}")),
        });
        let result = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "import { length } from './data.bin' with { type: 'bytes' }; length".to_owned(),
            )],
            "/entry.js",
        );
        assert!(matches!(result, Err(VmError::Resolution(_))), "{result:?}");
        Ok(())
    }

    #[test]
    fn json_module_invalid_text_and_named_imports_are_resolution_errors() -> Result<(), VmError> {
        {
            let mut realm = realm()?;
            let invalid = realm.eval_modules(
                &[
                    (
                        "/entry.js".to_owned(),
                        "import value from './bad.json' with { type: 'json' }; value".to_owned(),
                    ),
                    ("/bad.json".to_owned(), "{ notJson: 0 }".to_owned()),
                ],
                "/entry.js",
            );
            assert!(
                matches!(invalid, Err(VmError::Resolution(_))),
                "{invalid:?}"
            );
        }
        let mut realm = realm()?;
        let named = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import { name } from './data.json' with { type: 'json' }; name".to_owned(),
                ),
                ("/data.json".to_owned(), "{\"name\":1}".to_owned()),
            ],
            "/entry.js",
        );
        assert!(matches!(named, Err(VmError::Resolution(_))), "{named:?}");
        Ok(())
    }

    #[test]
    fn deferred_namespace_is_not_callable() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import defer * as ns from './dep.js'; let apply = ''; try { Reflect.apply(ns, null, []); } catch (e) { apply = e.name; } let construct = ''; try { Reflect.construct(ns, [], function () {}); } catch (e) { construct = e.name; } const keys = Reflect.ownKeys(ns).map((key) => typeof key === 'symbol' ? 'symbol' : key).join(','); apply + ':' + construct + ':' + keys + ':' + (typeof ns)".to_owned(),
                ),
                (
                    "/dep.js".to_owned(),
                    "export const bar = 2; export const foo = 1;".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "TypeError:TypeError:bar,foo,symbol:object");
        Ok(())
    }

    #[test]
    fn import_meta_is_one_null_prototype_object_per_module() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import { meta, getMeta } from './f.js'; const mine = import.meta; const same = (function () { return import.meta; })(); import.meta.added = 1; (mine === same) + ':' + (mine === meta) + ':' + (meta === getMeta()) + ':' + (Object.getPrototypeOf(mine) === null) + ':' + mine.added + ':' + (typeof mine)".to_owned(),
                ),
                (
                    "/f.js".to_owned(),
                    "export var meta = import.meta; export function getMeta() { return import.meta; }".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "true:false:true:true:1:object");
        let eval_name = realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "let name = ''; try { eval('import.meta'); name = 'ok'; } catch (e) { name = e.name; } try { Function('import.meta'); name += ':ok'; } catch (e) { name += ':' + e.name; } name".to_owned(),
            )],
            "/a.js",
        )?;
        assert_eq!(eval_name.value, "SyntaxError:SyntaxError");
        Ok(())
    }

    #[test]
    fn top_level_await_resolves_to_the_module_completion() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[("/a.js".to_owned(), "await Promise.resolve(7)".to_owned())],
            "/a.js",
        )?;
        assert_eq!(value.value, "7");
        Ok(())
    }

    #[test]
    fn top_level_await_runs_importers_after_the_dependency() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/entry.js".to_owned(),
                    "import './a.js'; Function('return this;')().order".to_owned(),
                ),
                (
                    "/a.js".to_owned(),
                    "import './b.js'; Function('return this;')().order += 'a';".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "await Promise.resolve(); Function('return this;')().order = 'b';".to_owned(),
                ),
            ],
            "/entry.js",
        )?;
        assert_eq!(value.value, "ba");
        Ok(())
    }

    #[test]
    fn top_level_await_cycle_runs_the_sync_participant_first() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm.eval_modules(
            &[
                (
                    "/a.js".to_owned(),
                    "import './b.js'; await Promise.resolve(); Function('return this;')().order += 'a'; Function('return this;')().order".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "import './a.js'; Function('return this;')().order = 'b';".to_owned(),
                ),
            ],
            "/a.js",
        )?;
        assert_eq!(value.value, "ba");
        Ok(())
    }

    #[test]
    fn top_level_await_rejection_rejects_the_importer() -> Result<(), VmError> {
        let mut realm = realm()?;
        let err = match realm.eval_modules(
            &[
                (
                    "/a.js".to_owned(),
                    "import './b.js'; Function('return this;')().order = 'a';".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "await Promise.reject(new Error('no'));".to_owned(),
                ),
            ],
            "/a.js",
        ) {
            Err(err) => err,
            Ok(value) => {
                return Err(VmError::Host(format!(
                    "expected a rejection, got {}",
                    value.value
                )));
            }
        };
        match err {
            VmError::Exception { name, message } => {
                assert_eq!(name, "Error");
                assert_eq!(message, "no");
            }
            other => return Err(VmError::Host(format!("expected an exception, got {other}"))),
        }
        Ok(())
    }

    #[test]
    fn module_import_sees_uninitialized_export() -> Result<(), VmError> {
        let mut realm = realm()?;
        let err = match realm.eval_modules(
            &[
                (
                    "/a.js".to_owned(),
                    "import { x } from './b.js'; export let y = x;".to_owned(),
                ),
                (
                    "/b.js".to_owned(),
                    "import { y } from './a.js'; export let x = y;".to_owned(),
                ),
            ],
            "/a.js",
        ) {
            Err(err) => err,
            Ok(value) => {
                return Err(VmError::Host(format!(
                    "expected ReferenceError, got {}",
                    value.value
                )));
            }
        };
        match err {
            VmError::Exception { name, .. } => assert_eq!(name, "ReferenceError"),
            other => {
                return Err(VmError::Host(format!(
                    "expected ReferenceError, got {other}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn arithmetic_closure_object_array_class_and_regexp() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(eval(&mut realm, "1+2*3")?, "7");
        assert_eq!(
            eval(
                &mut realm,
                "function f(a){return function(b){return a+b}} f(1)(2)"
            )?,
            "3"
        );
        assert_eq!(
            eval(&mut realm, "function F(){} F.prototype.x=1; (new F).x")?,
            "1"
        );
        assert_eq!(
            eval(&mut realm, "[1,2,3].map(x => x+1).join('-')")?,
            "2-3-4"
        );
        assert_eq!(
            eval(
                &mut realm,
                "new (class C { constructor(n){ this.n = n } get v(){ return this.n } })(3).v",
            )?,
            "3"
        );
        assert_eq!(eval(&mut realm, "/a+/.test('aaa')")?, "true");
        // Annex B: escape walks UTF-16 code units, and a non-strict for-in
        // initializer runs once before the right-hand side.
        assert_eq!(eval(&mut realm, "escape('\\u{10401}')")?, "%uD801%uDC01");
        assert_eq!(
            eval(&mut realm, "escape('\\ud834\\udf06')")?,
            "%uD834%uDF06"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var pair = '\\ud834\\udf06'; var lead = pair.substr(0, 1); var trail = pair.substr(1); lead.charCodeAt(0) + ':' + trail.charCodeAt(0) + ':' + (lead === trail)"
            )?,
            "55348:57094:false"
        );
        assert_throws(&mut realm, "''.match({ [Symbol.match]: 1 })", "TypeError")?;
        let trace = eval(
            &mut realm,
            r"
function probe(fn) {
  try { return fn(); } catch (e) { return 'THROW ' + e; }
}
probe(function() {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'simple';
}) + '/' + probe(function(x) {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'named';
}) + '/' + probe(function(..._) {
  arguments.toString();
  { arguments(); function arguments() {} arguments(); }
  arguments.toString();
  return 'rest';
})
",
        )?;
        assert_eq!(trace, "simple/named/rest");
        assert_eq!(
            eval(
                &mut realm,
                "var n = 0; for (var a = ++n in {x:1}); a + ':' + n"
            )?,
            "x:1"
        );
        // IsHTMLDDA is callable and returns null, so @@replace is invoked.
        realm.install_test262_host()?;
        assert_eq!(
            eval(
                &mut realm,
                "var o = $262.IsHTMLDDA; Object.defineProperty(o, Symbol.replace, { get: function() { return o; } }); 'ab'.replace(o)"
            )?,
            "null"
        );
        let strict = realm.eval("'use strict'; undeclared = 1");
        match strict {
            Err(VmError::Exception { name, .. }) if name == "ReferenceError" => {}
            other => {
                return Err(VmError::Host(format!(
                    "expected ReferenceError, got {other:?}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn regexp_last_index_is_an_observable_data_property() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §22.2.7.2 steps 4 and 15. `lastIndex` keeps the value
        // that was assigned — coercion happens only where a matcher reads it —
        // and every write is a strict `Set`, so a frozen cursor aborts.
        assert_eq!(
            eval(
                &mut realm,
                "var r = /a/; var boxed = { valueOf: function () { return 0; } };
                 r.lastIndex = boxed;
                 var found = r.exec('abc');
                 [found[0], r.lastIndex === boxed].join(',')"
            )?,
            "a,true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var r = /a/g; var hit = r.exec('abc'); [hit[0], r.lastIndex].join(',')"
            )?,
            "a,1"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var r = /a/g; r.lastIndex = Infinity;
                 [String(r.exec('abc')), r.lastIndex].join(',')"
            )?,
            "null,0"
        );
        assert_throws(
            &mut realm,
            "var r = /c/y; Object.defineProperty(r, 'lastIndex', { writable: false }); r.exec('abc')",
            "TypeError",
        )?;
        // The empty-match loops advance by code point under the `u` flag.
        assert_eq!(
            eval(
                &mut realm,
                "var m = /^|\\udf06/ug[Symbol.match]('\\ud834\\udf06'); m.length"
            )?,
            "1"
        );
        Ok(())
    }

    #[test]
    fn regexp_constructor_accepts_regexp_like_objects() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §22.2.4.1 steps 1-4. `IsRegExp` decides the shape of
        // the conversion, a same-constructor call answers its argument, and the
        // source arrives through an ordinary `source`/`flags` read.
        assert_eq!(
            eval(&mut realm, "var re = /x/i; RegExp(re) === re")?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var o = { source: 'a+', flags: 'i' };
                 o[Symbol.match] = true;
                 var made = new RegExp(o);
                 [made.source, made.flags, made instanceof RegExp].join(',')"
            )?,
            "a+,i,true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var o = { source: 'a+' };
                 Object.defineProperty(o, 'flags', { get: function () { throw new RangeError('unread'); } });
                 o[Symbol.match] = true;
                 new RegExp(o, 'g').flags"
            )?,
            "g"
        );
        assert_throws(
            &mut realm,
            "var o = {}; Object.defineProperty(o, 'source', { get: function () { throw new RangeError('boom'); } });
             o[Symbol.match] = true; new RegExp(o)",
            "RangeError",
        )?;
        Ok(())
    }

    #[test]
    fn regexp_empty_class_and_restricted_unicode_syntax() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §22.2.1.1 — `ClassRanges` may be empty, so `[]`
        // matches nothing and `[^]` matches any code unit.
        assert_eq!(
            eval(
                &mut realm,
                "var out = [new RegExp('[]').test(''), /[^]/.test('a'), /[]]/.test(']')];
                 out.join(',')"
            )?,
            "false,true,false"
        );
        // Annex B's `\c` digit extension is unavailable in Unicode mode, and a
        // standalone `}` is a SyntaxError there.
        assert_throws(&mut realm, "new RegExp('[\\\\c0]', 'u')", "SyntaxError")?;
        assert_throws(&mut realm, "new RegExp('}', 'u')", "SyntaxError")?;
        assert_eq!(
            eval(
                &mut realm,
                "new RegExp('[\\\\c0]').test(String.fromCharCode(0x10))"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn eval_source_keeps_unpaired_surrogates_in_literals() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A regular expression literal written through eval has real source
        // units, and an unpaired surrogate is one code unit — not U+FFFD.
        assert_eq!(
            eval(
                &mut realm,
                "var re = eval('/' + String.fromCharCode(0xD800) + '/');
                 [re.source === String.fromCharCode(0xD800),
                  re.source.length,
                  re.toString().charCodeAt(1),
                  re.test('a')].join(',')"
            )?,
            "true,1,55296,false"
        );
        // Annex B identity escape: the backslash stays part of the pattern
        // source and the surrogate is its operand.
        assert_eq!(
            eval(
                &mut realm,
                "var re = eval('/' + String.fromCharCode(0x5C) + String.fromCharCode(0xDC00) + '/');
                 [re.source === String.fromCharCode(0x5C) + String.fromCharCode(0xDC00),
                  re.source.length,
                  re.test('a')].join(',')"
            )?,
            "true,2,false"
        );
        // A string literal with a raw lone surrogate keeps the exact unit.
        assert_eq!(
            eval(
                &mut realm,
                "var s = eval(\"'\" + String.fromCharCode(0xDC00) + \"'\");
                 [s.length, s.charCodeAt(0)].join(',')"
            )?,
            "1,56320"
        );
        // A well-formed astral character is untouched by the exact-units path.
        assert_eq!(
            eval(
                &mut realm,
                "var re = eval('/' + String.fromCodePoint(0x1F600) + '/u');
                 [re.source === String.fromCodePoint(0x1F600),
                  re.test(String.fromCodePoint(0x1F600))].join(',')"
            )?,
            "true,true"
        );
        Ok(())
    }

    #[test]
    fn regexp_source_escapes_slashes_and_line_terminators() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §22.2.6.13.1 `EscapeRegExpPattern` — `/source/flags`
        // must parse back to an equivalent literal.
        assert_eq!(
            eval(
                &mut realm,
                "var out = [new RegExp('/').source, new RegExp('a/b').source,
                            new RegExp('\\n').source, String(new RegExp('/'))];
                 out.join('|')"
            )?,
            "\\/|a\\/b|\\n|/\\//"
        );
        Ok(())
    }

    #[test]
    fn regexp_escape_covers_whitespace_and_surrogates() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Proposal: `EncodeForRegExpEscape`. Whitespace outside the control
        // table and unpaired surrogates take the `\xNN`/`\uNNNN` form so the
        // output is a valid pattern in every flag combination.
        assert_eq!(
            eval(
                &mut realm,
                "var out = [RegExp.escape('\\uFEFF'), RegExp.escape('\\u00A0'),
                            RegExp.escape('\\u202F'), RegExp.escape(' '),
                            RegExp.escape('\\uD800'), RegExp.escape('a-b')];
                 out.join('|')"
            )?,
            "\\ufeff|\\xa0|\\u202f|\\x20|\\ud800|\\x61\\x2db"
        );
        Ok(())
    }

    #[test]
    fn regexp_prototype_is_an_ordinary_object() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §22.2.6 — the prototype carries no RegExp internal
        // slots, so it brands as an ordinary object and `exec` on it throws.
        assert_eq!(
            eval(
                &mut realm,
                "var out = [Object.prototype.toString.call(RegExp.prototype),
                            String(RegExp.prototype.lastIndex),
                            RegExp.prototype.source, String(RegExp.prototype)];
                 out.join(',')"
            )?,
            "[object Object],undefined,(?:),/(?:)/",
        );
        assert_throws(&mut realm, "RegExp.prototype.exec('')", "TypeError")?;
        assert_throws(&mut realm, "RegExp.prototype.test('')", "TypeError")?;
        Ok(())
    }

    #[test]
    fn regexp_symbol_methods_have_spec_lengths() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "[RegExp.prototype[Symbol.match].length,
                  RegExp.prototype[Symbol.search].length,
                  RegExp.prototype[Symbol.replace].length,
                  RegExp.prototype[Symbol.split].length,
                  RegExp.prototype[Symbol.matchAll].length].join(',')"
            )?,
            "1,1,2,2,1"
        );
        Ok(())
    }

    #[test]
    fn splice_past_uint32_length_is_a_range_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Two inserts at length 2^32-2 would wrap a u32 length. The spec
        // rejects an array length above 2^32-1 with RangeError.
        assert_throws(
            &mut realm,
            "var a = []; a.length = 4294967294; a.splice(4294967294, 0, 1, 2)",
            "RangeError",
        )?;
        Ok(())
    }

    fn assert_throws(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
        match realm.eval(source) {
            Err(VmError::Exception { name, .. }) if name == expected => Ok(()),
            other => Err(VmError::Host(format!(
                "expected {expected} from {source:?}, got {other:?}"
            ))),
        }
    }

    #[test]
    fn eval_completion_directness_and_non_string_inputs() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §19.2.1, §19.2.1.1 steps 2 and 30. Non-strings are
        // returned unchanged and an empty/non-value-producing completion is undefined.
        assert_eq!(eval(&mut realm, "eval('1;2')")?, "2");
        assert_eq!(eval(&mut realm, "eval.length")?, "1");
        assert_eq!(
            eval(
                &mut realm,
                "delete eval.length; eval.hasOwnProperty('length') + ':' + eval.length"
            )?,
            "false:0"
        );
        assert_throws(&mut realm, "new eval('')", "TypeError")?;
        assert_eq!(
            eval(&mut realm, "eval('var completionless = 1')")?,
            "undefined"
        );
        assert_eq!(eval(&mut realm, "eval('')")?, "undefined");
        assert_eq!(
            eval(
                &mut realm,
                "var objectInput = {x: 1}; eval(objectInput) === objectInput"
            )?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "eval(3) === 3 && eval(null) === null")?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var symInput = Symbol('s'); eval(symInput) === symInput"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { eval('throw new TypeError(\\'boom\\')') } catch (e) { e.name + ':' + e.message }"
            )?,
            "TypeError:boom"
        );
        // `(0, eval)` and another reference are indirect; the parenthesized exact
        // identifier remains a direct-eval syntactic form (ECMA-262 §13.3.6.1).
        assert_eq!(
            eval(
                &mut realm,
                "function indirectLocal() { var x = 1; (0,eval)('x = 9'); return x } indirectLocal()"
            )?,
            "1"
        );
        assert_eq!(
            eval(
                &mut realm,
                "function directLocal() { var x = 1; (eval)('x = 9'); return x } directLocal()"
            )?,
            "9"
        );
        assert_eq!(
            eval(
                &mut realm,
                "function shadowed(eval) { return eval('1') } shadowed(function() { return 7 })"
            )?,
            "7"
        );
        assert_eq!(
            eval(
                &mut realm,
                "function intrinsicParam(eval) { var x = 1; eval('x = 4'); return x } intrinsicParam(eval)"
            )?,
            "4"
        );
        Ok(())
    }

    #[test]
    fn eval_environments_strictness_closures_this_newtarget_and_super() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §19.2.1.1 steps 16–18 and its note. Non-strict direct
        // eval instantiates vars/functions in the caller VariableEnvironment;
        // lexical declarations always stay in the fresh eval LexicalEnvironment.
        assert_eq!(
            eval(
                &mut realm,
                "function directVars() { var x = 1; eval('x = 4; var inserted = 5; function hoisted(){ return x + inserted }; let hidden = 6'); return inserted + hoisted() + (typeof hidden === 'undefined' ? 1 : 0) } directVars()"
            )?,
            "15"
        );
        assert_eq!(eval(&mut realm, "typeof inserted")?, "undefined");
        assert_eq!(eval(&mut realm, "typeof hoisted")?, "undefined");
        assert_eq!(eval(&mut realm, "eval('let confined = 8; confined')")?, "8");
        assert_eq!(eval(&mut realm, "typeof confined")?, "undefined");
        assert_eq!(
            eval(
                &mut realm,
                "var evalClosure; eval('let captured = 8; evalClosure = function(){ return captured }'); evalClosure()"
            )?,
            "8"
        );
        // Strict eval code (whether inherited or declared) confines vars to eval.
        assert_eq!(
            eval(
                &mut realm,
                "function strictCaller() { 'use strict'; var x = 1; eval('var strictHidden = 2; x = 3'); return x + (typeof strictHidden === 'undefined' ? 1 : 0) } strictCaller()"
            )?,
            "4"
        );
        assert_eq!(
            eval(
                &mut realm,
                "function strictSource() { var x = 1; eval('\\'use strict\\'; var strictHidden2 = 2; x = 4'); return x + (typeof strictHidden2 === 'undefined' ? 1 : 0) } strictSource()"
            )?,
            "5"
        );
        assert_eq!(
            eval(
                &mut realm,
                "function strictWith() { 'use strict'; try { eval('with ({}) {}'); return 'no error' } catch (e) { return e.name } } strictWith()"
            )?,
            "SyntaxError"
        );
        // Indirect eval uses the global environment even in a function.
        assert_eq!(
            eval(
                &mut realm,
                "function indirectGlobal() { var x = 1; (0,eval)('x = 9; var indirectInserted = 2'); return x } indirectGlobal()"
            )?,
            "1"
        );
        assert_eq!(eval(&mut realm, "indirectInserted")?, "2");
        // `this` and `new.target` follow a direct caller; indirect/top-level eval
        // rejects `new.target` as required by §19.2.1.1 step 11.5.
        assert_eq!(
            eval(
                &mut realm,
                "function thisEval() { return eval('this === globalThis') } thisEval()"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var targetSeen; function Target() { targetSeen = eval('new.target === Target') } new Target(); targetSeen"
            )?,
            "true"
        );
        assert_throws(&mut realm, "eval('new.target')", "SyntaxError")?;
        assert_throws(&mut realm, "(0,eval)('new.target')", "SyntaxError")?;
        // Super property/call permissions follow the direct caller. The super()
        // case initializes the caller's derived-constructor this binding.
        assert_eq!(
            eval(
                &mut realm,
                "var superProto = {x: 42}; var superObj = {__proto__: superProto, m() { return eval('super.x') }}; superObj.m()"
            )?,
            "42"
        );
        assert_throws(&mut realm, "eval('super.x')", "SyntaxError")?;
        assert_eq!(
            eval(
                &mut realm,
                "class EvalBase { constructor() { this.base = 2 } } class EvalDerived extends EvalBase { constructor() { eval('super()'); this.own = this.base + 1 } } new EvalDerived().own"
            )?,
            "3"
        );
        Ok(())
    }

    #[test]
    fn bigint_literals_arithmetic_and_errors() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §6.1.6.2, §12.8.3, §13.15.3.
        assert_eq!(eval(&mut realm, "1n + 2n")?, "3");
        assert_eq!(realm.eval("1n + 2n")?.type_of, "bigint");
        assert_eq!(eval(&mut realm, "typeof 1n")?, "bigint");
        assert_eq!(eval(&mut realm, "typeof 1n === 'bigint'")?, "true");
        assert_eq!(eval(&mut realm, "5n - 8n")?, "-3");
        assert_eq!(eval(&mut realm, "6n * 7n")?, "42");
        assert_eq!(eval(&mut realm, "-5n")?, "-5");
        assert_eq!(eval(&mut realm, "10n / 3n")?, "3");
        assert_eq!(eval(&mut realm, "-10n / 3n")?, "-3");
        assert_eq!(eval(&mut realm, "10n % 3n")?, "1");
        assert_eq!(eval(&mut realm, "-10n % 3n")?, "-1");
        assert_eq!(eval(&mut realm, "2n ** 64n")?, "18446744073709551616");
        assert_eq!(
            eval(&mut realm, "9007199254740993n + 1n")?,
            "9007199254740994"
        );
        assert_eq!(eval(&mut realm, "0xFFn + 0b1n + 0o10n")?, "264");
        assert_eq!(eval(&mut realm, "1n << 64n")?, "18446744073709551616");
        assert_eq!(eval(&mut realm, "-8n >> 2n")?, "-2");
        assert_eq!(eval(&mut realm, "-1n >> 100n")?, "-1");
        assert_eq!(eval(&mut realm, "(6n & 3n) + (4n | 1n) + (5n ^ 3n)")?, "13");
        assert_eq!(eval(&mut realm, "~0n")?, "-1");
        assert_eq!(eval(&mut realm, "-0n === 0n")?, "true");
        assert_eq!(eval(&mut realm, "2n < 3n && 3n >= 3n")?, "true");
        assert_eq!(eval(&mut realm, "2n < 3 && 3n > 2.5")?, "true");
        assert_eq!(eval(&mut realm, "1n == 1 && !(1n === 1)")?, "true");
        assert_eq!(eval(&mut realm, "1n == '1' && 0n == false")?, "true");
        assert_eq!(eval(&mut realm, "'x' + 1n")?, "x1");
        assert_eq!(eval(&mut realm, "!0n && !(!1n)")?, "true");
        assert_eq!(eval(&mut realm, "let a = 1n; a += 2n; a")?, "3");
        assert_eq!(eval(&mut realm, "let c = 1n; c++; ++c")?, "3");
        assert_eq!(eval(&mut realm, "let d = 3; d++; d")?, "4");
        assert_eq!(eval(&mut realm, "let o = {v: 40n}; o.v + 2n")?, "42");
        assert_eq!(
            eval(&mut realm, "function inc(x){ return x + 1n } inc(41n)")?,
            "42"
        );
        assert_eq!(eval(&mut realm, "Number(42n)")?, "42");
        assert_eq!(
            eval(&mut realm, "try { 1n + 1 } catch (e) { e.name }")?,
            "TypeError"
        );
        assert_throws(&mut realm, "1n + 1", "TypeError")?;
        assert_throws(&mut realm, "1n - 1", "TypeError")?;
        assert_throws(&mut realm, "1n * 2", "TypeError")?;
        assert_throws(&mut realm, "+1n", "TypeError")?;
        assert_throws(&mut realm, "1n >>> 1n", "TypeError")?;
        assert_throws(&mut realm, "Math.abs(1n)", "TypeError")?;
        assert_throws(&mut realm, "JSON.stringify(1n)", "TypeError")?;
        assert_throws(&mut realm, "1n / 0n", "RangeError")?;
        assert_throws(&mut realm, "1n % 0n", "RangeError")?;
        assert_throws(&mut realm, "2n ** -1n", "RangeError")?;
        // Bindings and snapshots keep the side table.
        eval(&mut realm, "let kept = 41n")?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "kept = 1n")?;
        realm.restore(&saved)?;
        assert_eq!(eval(&mut realm, "kept + 1n")?, "42");
        Ok(())
    }

    #[test]
    fn bigint_global_and_fixed_width_wrapping() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §21.2.1.1 (`BigInt(value)`), §7.1.13 (`ToBigInt`),
        // §7.1.14 (`StringToBigInt`), §21.2.2.1–2 (`asIntN` / `asUintN`).
        assert_eq!(eval(&mut realm, "typeof BigInt")?, "function");
        assert_eq!(eval(&mut realm, "BigInt.length")?, "1");
        assert_eq!(eval(&mut realm, "BigInt(42) === 42n")?, "true");
        assert_eq!(realm.eval("BigInt(42)")?.type_of, "bigint");
        assert_eq!(eval(&mut realm, "BigInt(-7)")?, "-7");
        assert_eq!(eval(&mut realm, "BigInt(42n) === 42n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt('0x10') === 16n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt('  -12 ') === -12n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt('') === 0n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt(true) === 1n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt(false) === 0n")?, "true");
        assert_eq!(
            eval(
                &mut realm,
                "BigInt({ valueOf: function () { return '9' } }) === 9n"
            )?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "try { BigInt('x') } catch (e) { e.name }")?,
            "SyntaxError"
        );
        assert_throws(&mut realm, "BigInt(1.5)", "RangeError")?;
        assert_throws(&mut realm, "BigInt(NaN)", "RangeError")?;
        assert_throws(&mut realm, "BigInt(Infinity)", "RangeError")?;
        assert_throws(&mut realm, "BigInt(-Infinity)", "RangeError")?;
        assert_throws(&mut realm, "BigInt('x')", "SyntaxError")?;
        assert_throws(&mut realm, "BigInt('1.5')", "SyntaxError")?;
        assert_throws(&mut realm, "BigInt(undefined)", "TypeError")?;
        assert_throws(&mut realm, "BigInt()", "TypeError")?;
        assert_throws(&mut realm, "BigInt(null)", "TypeError")?;
        assert_throws(&mut realm, "BigInt(Symbol())", "TypeError")?;
        assert_throws(&mut realm, "new BigInt(1n)", "TypeError")?;
        // Fixed-width wrapping, including `ToIndex` / `ToBigInt` argument
        // conversion (a Number value converts only through `BigInt` itself).
        assert_eq!(eval(&mut realm, "BigInt.asIntN(8, 255n) === -1n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt.asUintN(8, -1n) === 255n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt.asIntN(0, 5n) === 0n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt.asUintN(0, -5n) === 0n")?, "true");
        assert_eq!(
            eval(&mut realm, "BigInt.asIntN(8, 128n) === -128n")?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "BigInt.asIntN(8, -129n) === 127n")?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "BigInt.asUintN(64, -1n) === 18446744073709551615n"
            )?,
            "true"
        );
        assert_eq!(eval(&mut realm, "BigInt.asIntN(8, '255') === -1n")?, "true");
        assert_eq!(eval(&mut realm, "BigInt.asUintN(2.9, -1n) === 3n")?, "true");
        assert_eq!(
            eval(&mut realm, "BigInt.asIntN(undefined, 5n) === 0n")?,
            "true"
        );
        assert_throws(&mut realm, "BigInt.asIntN(-1, 1n)", "RangeError")?;
        assert_throws(&mut realm, "BigInt.asUintN(-2, 1n)", "RangeError")?;
        assert_throws(&mut realm, "BigInt.asIntN(8, 255)", "TypeError")?;
        assert_throws(&mut realm, "BigInt.asIntN(8, undefined)", "TypeError")?;
        assert_throws(&mut realm, "BigInt.asIntN(8n, 1n)", "TypeError")?;
        assert_throws(&mut realm, "BigInt.asIntN(8, 'x')", "SyntaxError")?;
        // The global survives a realm snapshot through its stable native ids.
        let saved = realm.snapshot()?;
        realm.restore(&saved)?;
        assert_eq!(
            eval(&mut realm, "BigInt('3') + BigInt.asUintN(4, -1n)")?,
            "18"
        );
        Ok(())
    }

    #[test]
    fn bigint_prototype_boxes_converts_and_formats() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var boxed = Object(-18446744073709551617n); typeof boxed"
            )?,
            "object"
        );
        for source in [
            "Object.getPrototypeOf(boxed) === BigInt.prototype",
            "Object.getPrototypeOf(1n) === BigInt.prototype",
            "Object.getPrototypeOf(BigInt.prototype) === Object.prototype",
            "BigInt.prototype.constructor === BigInt",
            "boxed.valueOf() === -18446744073709551617n",
            "BigInt(boxed) === boxed.valueOf()",
            "boxed + 1n === -18446744073709551616n",
            "boxed == -18446744073709551617n",
            "boxed !== boxed.valueOf()",
            "BigInt.prototype[Symbol.toStringTag] === 'BigInt'",
            "BigInt.prototype.toString.length === 0",
            "BigInt.prototype.toLocaleString.length === 0",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        for (source, expected) in [
            ("boxed.toString(16)", "-10000000000000001"),
            ("(18446744073709551616n).toString(16)", "10000000000000000"),
            (
                "(35n).toString({ valueOf: function() { return 36.9 } })",
                "z",
            ),
            ("(8n).toString(2)", "1000"),
            ("(0n).toString(36)", "0"),
            ("boxed.toLocaleString()", "-18,446,744,073,709,551,617"),
            ("Object.prototype.toString.call(1n)", "[object BigInt]"),
            ("Object.prototype.toString.call(boxed)", "[object BigInt]"),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected);
        }
        assert_throws(&mut realm, "BigInt.prototype.valueOf()", "TypeError")?;
        assert_throws(
            &mut realm,
            "BigInt.prototype.toString.call(Object.create(BigInt.prototype), 1)",
            "TypeError",
        )?;
        assert_throws(&mut realm, "(1n).toString(37)", "RangeError")?;
        assert_throws(&mut realm, "(1n).toString(null)", "RangeError")?;
        assert_throws(&mut realm, "(1n).toString(2n)", "TypeError")?;
        assert_throws(&mut realm, "JSON.stringify(boxed)", "TypeError")?;
        assert_throws(&mut realm, "JSON.stringify(1n)", "TypeError")?;

        let saved = realm.snapshot()?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        assert_eq!(
            eval(&mut realm, "boxed.toString()")?,
            "-18446744073709551617"
        );
        assert_eq!(
            eval(
                &mut realm,
                "BigInt.prototype.toJSON = function(key) { return key + ':' + this.toString() }; JSON.stringify({ p: 1n, w: boxed })"
            )?,
            r#"{"p":"p:1","w":"w:-18446744073709551617"}"#
        );
        Ok(())
    }

    #[test]
    fn stringify_survives_a_scavenge_mid_walk() -> Result<(), VmError> {
        // `JSON.stringify` walks live containers while allocating escaped text
        // and key lists. The container is only reachable through the recursion
        // at that point, so a scavenge mid-walk used to leave it dangling and
        // the walk failed with a dead GC pointer. The tiny test nursery makes
        // the walk collect many times (ECMA-262 §25.5.2).
        let mut realm = realm()?;
        let deep = r"
            var root = {};
            for (var i = 0; i < 120; i++) {
                var node = {};
                for (var j = 0; j < 16; j++) {
                    node['k' + j] = { v: j, s: 'x'.repeat(48) };
                }
                root['n' + i] = node;
            }
            JSON.stringify(root).length > 1000
        ";
        assert_eq!(eval(&mut realm, deep)?, "true");
        Ok(())
    }

    #[test]
    fn snapshot_and_minor_gc_keep_bindings() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(&mut realm, "let x = 1")?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "x = 2")?;
        realm.restore(&saved)?;
        assert_eq!(eval(&mut realm, "x")?, "1");
        eval(&mut realm, "let o = {a:1}")?;
        realm.collect_minor()?;
        assert_eq!(eval(&mut realm, "o.a")?, "1");
        assert_eq!(
            eval(
                &mut realm,
                "let fs = []; for (let i = 0; i < 3; i++) fs.push(() => i); fs[0]()+fs[2]()",
            )?,
            "2"
        );
        Ok(())
    }

    #[test]
    fn map_constructor_methods_and_iteration() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §24.1.1–§24.1.3 (Map constructor, prototype methods, size, @@toStringTag).
        for source in [
            "typeof Map === 'function'",
            "Map.length === 0",
            "new Map().size === 0",
            "new Map(null).size === 0",
            "new Map(undefined).size === 0",
            "new Map([]).size === 0",
            "new Map([['a', 1], ['b', 2]]).size === 2",
            "new Map().set('a', 1).set('b', 2).get('a') === 1",
            "Object.getPrototypeOf(Map.prototype) === Object.prototype",
            "Map.prototype.constructor === Map",
            "Object.getPrototypeOf(new Map()) === Map.prototype",
            "Map.prototype[Symbol.toStringTag] === 'Map'",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(&mut realm, "Object.prototype.toString.call(new Map())")?,
            "[object Map]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var m = new Map(); m.set('b', 1); m.set('a', 2); m.set('b', 3); \
                 var order = []; for (const key of m.keys()) order.push(key + ':' + m.get(key)); \
                 order.join(',')"
            )?,
            "b:3,a:2"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var z = new Map(); z.set(-0, 'z'); \
                 var zero = z.get(0) === 'z' && z.get(-0) === 'z' && z.has(0) && z.size === 1; \
                 z.set(0, 'q'); zero = zero && z.get(-0) === 'q' && z.size === 1; \
                 z.set(NaN, 'x'); z.set(NaN, 'y'); \
                 var nan = z.get(NaN) === 'y' && z.has(NaN) && z.size === 2; \
                 var a = {}; var b = {}; z.set(a, 1); z.set(b, 2); z.set(a, 3); \
                 var obj = z.get(a) === 3 && z.get(b) === 2 && z.get({}) === undefined && z.size === 4; \
                 zero && nan && obj"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var d = new Map([['a', 1], ['b', 2], ['c', 3]]); \
                 var ok = d.delete('b') === true && d.delete('b') === false && d.size === 2; \
                 ok = ok && d.has('a') && d.has('c') && d.has('b') === false && d.get('b') === undefined; \
                 d.set('b', 4); var order = []; for (const key of d.keys()) order.push(key); \
                 var ordered = order.join(','); d.clear(); \
                 ok && ordered === 'a,c,b' && d.size === 0 && d.has('a') === false"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var m = new Map([['a', 1], ['b', 2]]); var box = {tag: 'T'}; var log = []; \
                 m.forEach(function(value, key, map) { \
                   log.push(key + ':' + value + ':' + (map === m) + ':' + this.tag); \
                 }, box); log.join(',')"
            )?,
            "a:1:true:T,b:2:true:T"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var m = new Map([['a', 1], ['b', 2]]); \
                 var entries = []; for (const pair of m) entries.push(pair[0] + ':' + pair[1]); \
                 var again = []; for (const pair of m.entries()) again.push(pair[0]); \
                 var keys = []; for (const key of m.keys()) keys.push(key); \
                 var values = []; for (const value of m.values()) values.push(value); \
                 entries.join(',') + '|' + again.join(',') + '|' + keys.join(',') + '|' + values.join(',')"
            )?,
            "a:1,b:2|a,b|a,b|1,2"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var m = new Map([['a', 1]]); var seen = []; \
                 for (const key of m.keys()) { seen.push(key); if (key === 'a') m.set('b', 2); } \
                 seen.join(',')"
            )?,
            "a,b"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var m = new Map([['a', 1], ['b', 2]]); var seen = []; \
                 for (const key of m.keys()) { seen.push(key); m.delete(key); } \
                 seen.join(',') + String(m.size)"
            )?,
            "a,b0"
        );
        for source in [
            "Map()",
            "new Map([1])",
            "new Map([null])",
            "new Map(1)",
            "Map.prototype.get.call({}, 1)",
            "Map.prototype.set.call(1, 'a', 1)",
            "Map.prototype.has.call(null, 1)",
            "Map.prototype.delete.call(undefined, 1)",
            "Map.prototype.clear.call('x')",
            "Map.prototype.forEach.call([], function() {})",
            "Map.prototype.keys.call({})",
            "Map.prototype.values.call(1)",
            "Map.prototype.entries.call(null)",
            "Map.prototype[Symbol.iterator].call(undefined)",
            "Map.prototype.size",
            "Object.create(Map.prototype).size",
            "new Map().forEach(1)",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        Ok(())
    }

    #[test]
    fn temporal_values_use_temporal_rs_semantics() -> Result<(), VmError> {
        let mut realm = realm()?;
        let cases = [
            ("typeof Temporal", "object"),
            (
                "Object.prototype.toString.call(Temporal)",
                "[object Temporal]",
            ),
            (
                "Temporal.PlainDate.from('2024-01-31').add({months: 1}).toString()",
                "2024-02-29",
            ),
            (
                "Temporal.Duration.from('P1Y2M3DT4H').round({largestUnit: 'day', \
                 relativeTo: '2024-01-01'}).toString()",
                "P428DT4H",
            ),
            (
                "Temporal.ZonedDateTime.from('2024-03-10T01:30[America/New_York]')\
                 .add({hours: 1}).toString()",
                "2024-03-10T03:30:00-04:00[America/New_York]",
            ),
            (
                "Temporal.Instant.fromEpochMilliseconds(0).toZonedDateTimeISO('Asia/Tokyo').hour",
                "9",
            ),
            (
                "Temporal.PlainDate.from('2024-03-01').withCalendar('hebrew').monthCode",
                "M05L",
            ),
            (
                "new Temporal.PlainTime(23, 59, 59).round('hour').toString()",
                "00:00:00",
            ),
            ("Temporal.PlainYearMonth.from('2024-02').daysInMonth", "29"),
            (
                "Temporal.PlainMonthDay.from('02-29').toPlainDate({year: 2023}).toString()",
                "2023-02-28",
            ),
            (
                "new Date(1000).toTemporalInstant().epochNanoseconds",
                "1000000000",
            ),
            ("Temporal.Now.instant() instanceof Temporal.Instant", "true"),
            ("typeof Temporal.Now.timeZoneId()", "string"),
            (
                "Number(8692288669465520373761n) === 8692288669465520373761",
                "true",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn zoned_date_time_with_prefers_the_receiver_offset_by_default() -> Result<(), VmError> {
        let mut realm = realm()?;
        let cases = [
            // A change that crosses a DST boundary keeps the wall-clock time
            // and takes the zone's offset at the new date.
            (
                "Temporal.ZonedDateTime.from('2024-01-15T12:00[America/Vancouver]')\
                 .with({month: 7}).toString()",
                "2024-07-15T12:00:00-07:00[America/Vancouver]",
            ),
            // A wall-clock time inside the spring-forward gap resolves with
            // the `compatible` disambiguation.
            (
                "Temporal.ZonedDateTime.from('2024-03-10T12:00[America/Vancouver]')\
                 .with({hour: 2, minute: 30}).toString()",
                "2024-03-10T03:30:00-07:00[America/Vancouver]",
            ),
            // In the repeated fall-back hour the receiver's offset selects
            // the matching occurrence.
            (
                "Temporal.ZonedDateTime.from('2024-11-03T01:30-08:00[America/Vancouver]')\
                 .with({minute: 45}).toString()",
                "2024-11-03T01:45:00-08:00[America/Vancouver]",
            ),
            (
                "Temporal.ZonedDateTime.from('2024-01-15T12:00[America/Vancouver]')\
                 .with({month: 7}, {offset: 'ignore'}).toString()",
                "2024-07-15T12:00:00-07:00[America/Vancouver]",
            ),
            (
                "Temporal.ZonedDateTime.from('2024-01-15T12:00[America/Vancouver]')\
                 .with({month: 7, offset: '-08:00'}, {offset: 'use'}).toString()",
                "2024-07-15T13:00:00-07:00[America/Vancouver]",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        assert_throws(
            &mut realm,
            "Temporal.ZonedDateTime.from('2024-01-15T12:00[America/Vancouver]')\
             .with({month: 7}, {offset: 'reject'})",
            "RangeError",
        )
    }

    #[test]
    fn bare_islamic_calendar_identifier_is_not_an_available_calendar() -> Result<(), VmError> {
        let mut realm = realm()?;
        for source in [
            "Temporal.PlainDate.from({year: 1500, month: 1, day: 1, calendar: 'islamic'})",
            "Temporal.ZonedDateTime.from({year: 1500, month: 1, day: 1, calendar: 'islamic'})",
            "Temporal.PlainDate.from('2024-01-01[u-ca=islamic]')",
            "Temporal.PlainYearMonth.from('2024-01-01[u-ca=islamic]')",
            "Temporal.ZonedDateTime.from('2024-01-01T00:00[UTC][u-ca=islamic]')",
            "new Temporal.PlainDate(2024, 1, 1, 'Islamic')",
            "Temporal.PlainDate.from('2024-01-01').withCalendar('islamic')",
            "Temporal.PlainDate.from('2024-01-01').withCalendar('islamic-rgsa')",
            "new Temporal.Duration(0, 1).total({unit: 'days', \
             relativeTo: '2024-01-01[u-ca=islamic]'})",
        ] {
            assert_throws(&mut realm, source, "RangeError")?;
        }
        assert_eq!(
            eval(
                &mut realm,
                "Temporal.PlainDate.from('2024-01-01[u-ca=islamic-tbla]').calendarId",
            )?,
            "islamic-tbla"
        );
        Ok(())
    }

    #[test]
    fn temporal_objects_are_branded_and_described_per_spec() -> Result<(), VmError> {
        let mut realm = realm()?;
        let cases = [
            // Brand checks: prototype methods reject foreign receivers.
            (
                "try { Temporal.PlainDate.prototype.toString.call({}) } \
                 catch (e) { e instanceof TypeError }",
                "true",
            ),
            (
                "try { Temporal.Instant.prototype.add.call(new Temporal.Duration(), {}) } \
                 catch (e) { e instanceof TypeError }",
                "true",
            ),
            (
                "try { Temporal.PlainDate(2024, 1, 1) } catch (e) { e instanceof TypeError }",
                "true",
            ),
            (
                "try { +new Temporal.Duration(1) } catch (e) { e instanceof TypeError }",
                "true",
            ),
            (
                "try { new Temporal.PlainDate(2024, 2, 30) } catch (e) { e instanceof RangeError }",
                "true",
            ),
            // Descriptors.
            (
                "JSON.stringify(Object.getOwnPropertyDescriptor(globalThis, 'Temporal'))\
                 .includes('\"enumerable\":false')",
                "true",
            ),
            (
                "let d = Object.getOwnPropertyDescriptor(Temporal.PlainDate.prototype, 'year'); \
                 [typeof d.get, d.set, d.enumerable, d.configurable, d.get.name].join()",
                // ECMA-262 §17: built-in accessors are non-enumerable.
                "function,,false,true,get year",
            ),
            (
                "Temporal.ZonedDateTime.prototype[Symbol.toStringTag]",
                "Temporal.ZonedDateTime",
            ),
            (
                "[Temporal.PlainDateTime.length, Temporal.Duration.compare.length].join()",
                "3,2",
            ),
            // Subclassing goes through NewTarget's prototype.
            (
                "class D extends Temporal.PlainDate {}; let s = new D(2024, 5, 6); \
                 [s instanceof D, s.day, s.add({days: 1}) instanceof D].join()",
                "true,6,false",
            ),
        ];
        for (source, expected) in cases {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn temporal_slots_survive_snapshot_and_collection() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "let vals = [ \
               new Temporal.Instant(1700000000123456789n), \
               new Temporal.Duration(1, 2, 3, 4, 5, 6, 7, 8, 9, 10), \
               Temporal.PlainDate.from('2024-03-01[u-ca=hebrew]'), \
               new Temporal.PlainTime(1, 2, 3, 4, 5, 6), \
               Temporal.PlainDateTime.from('-000044-03-15T12:30:00.5[u-ca=gregory]'), \
               new Temporal.PlainYearMonth(2024, 2, 'iso8601', 15), \
               new Temporal.PlainMonthDay(2, 29, 'iso8601', 2000), \
               Temporal.PlainYearMonth.from('2024-03-01[u-ca=japanese]'), \
               Temporal.ZonedDateTime.from('2024-07-01T12:00+02:00[Europe/Berlin][u-ca=islamic-civil]'), \
               new Temporal.ZonedDateTime(0n, '+05:30') ]; \
             const show = () => vals.map(v => v.toString({calendarName: 'always'})).join(' ');",
        )?;
        let before = eval(&mut realm, "show()")?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "vals = [];")?;
        realm.collect_major()?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        realm.collect_major()?;
        assert_eq!(eval(&mut realm, "show()")?, before);
        assert_eq!(
            eval(
                &mut realm,
                "vals.map(v => Object.getPrototypeOf(v) === Temporal[v.constructor.name].prototype).join()"
            )?,
            "true,true,true,true,true,true,true,true,true,true"
        );
        // Intrinsics stay reachable for natives after restore and collection.
        assert_eq!(
            eval(&mut realm, "vals[2].add({days: 1}).toString()")?,
            "2024-03-02[u-ca=hebrew]"
        );
        assert_eq!(eval(&mut realm, "vals[8].timeZoneId")?, "Europe/Berlin");
        Ok(())
    }

    #[test]
    fn map_snapshot_restores_plain_values_and_map_entries() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A realm snapshotted before any Map use still restores, including a BigInt.
        eval(&mut realm, "let plain = {a: 1}; let n = 41n;")?;
        let before = realm.snapshot()?;
        eval(&mut realm, "plain = {a: 2}; n = 1n;")?;
        realm.restore(&before)?;
        assert_eq!(eval(&mut realm, "plain.a")?, "1");
        assert_eq!(eval(&mut realm, "n + 1n")?, "42");
        assert_eq!(eval(&mut realm, "new Map().size")?, "0");
        assert_eq!(eval(&mut realm, "typeof Map")?, "function");

        eval(
            &mut realm,
            "let key = {id: 'k'}; let m = new Map(); m.set(key, 99n); m.set('s', 1);",
        )?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "m.clear(); key = {};")?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        assert_eq!(eval(&mut realm, "m.get(key) === 99n")?, "true");
        assert_eq!(eval(&mut realm, "m.get('s')")?, "1");
        assert_eq!(eval(&mut realm, "m.size")?, "2");
        assert_eq!(eval(&mut realm, "key.id")?, "k");
        assert_eq!(
            eval(&mut realm, "Object.prototype.toString.call(m)")?,
            "[object Map]"
        );
        Ok(())
    }

    #[test]
    fn set_constructor_methods_and_iteration() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §24.2.1–§24.2.3.
        for source in [
            "typeof Set === 'function'",
            "Set.length === 0",
            "new Set().size === 0",
            "new Set(null).size === 0",
            "new Set(undefined).size === 0",
            "new Set([]).size === 0",
            "new Set([1, 1, 2]).size === 2",
            "new Set().add(1).add(1).has(1)",
            "Set.prototype.keys === Set.prototype.values",
            "Set.prototype[Symbol.iterator] === Set.prototype.values",
            "Object.getPrototypeOf(Set.prototype) === Object.prototype",
            "Set.prototype.constructor === Set",
            "Object.getPrototypeOf(new Set()) === Set.prototype",
            "Set.prototype[Symbol.toStringTag] === 'Set'",
            "new Set([0, -0]).size === 1",
            "1 / new Set([-0]).values().next().value === Infinity",
            "1 / new Map([[-0, 1]]).keys().next().value === Infinity",
            "new Set([NaN, NaN]).size === 1",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(&mut realm, "Object.prototype.toString.call(new Set())")?,
            "[object Set]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var s = new Set(); s.add('b'); s.add('a'); s.add('b'); \
                 var order = []; for (const v of s) order.push(v); order.join(',')",
            )?,
            "b,a"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var box = {tag: 7}; var seen = []; s.forEach(function(v, k, set) { seen.push(v + ':' + k + ':' + (set === s) + ':' + (this.tag === 7)); }, box); seen.join('|')",
            )?,
            "b:b:true:true|a:a:true:true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var pairs = []; for (const e of s.entries()) pairs.push(e.join('=')); pairs.join(',')"
            )?,
            "b=b,a=a"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var a = {}; var b = {}; var held = new Set([a]); held.has(a) && !held.has(b) && held.delete(a) && held.size === 0",
            )?,
            "true"
        );
        assert_throws(&mut realm, "Set()", "TypeError")?;
        assert_throws(&mut realm, "Set.prototype.add(1)", "TypeError")?;
        assert_throws(
            &mut realm,
            "Set.prototype.has.call(new Map(), 1)",
            "TypeError",
        )?;
        assert_throws(&mut realm, "new Set().forEach(1)", "TypeError")?;

        eval(&mut realm, "let plain = {a: 1}; let n = 41n;")?;
        let before = realm.snapshot()?;
        eval(&mut realm, "plain = {a: 2};")?;
        realm.restore(&before)?;
        assert_eq!(eval(&mut realm, "plain.a")?, "1");
        assert_eq!(eval(&mut realm, "n + 1n")?, "42");
        assert_eq!(eval(&mut realm, "new Set().size")?, "0");

        eval(
            &mut realm,
            "let key = {id: 'k'}; let live = new Set([key, 99n]);",
        )?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "live.clear(); key = {};")?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        assert_eq!(eval(&mut realm, "live.has(key) && live.has(99n)")?, "true");
        assert_eq!(eval(&mut realm, "live.size")?, "2");
        assert_eq!(eval(&mut realm, "key.id")?, "k");
        Ok(())
    }

    #[test]
    fn array_find_some_every_and_at() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §23.1.3 `find`, `findIndex`, `some`, `every`, and `at`.
        for source in [
            "var seen = []; var found = [1, 2, 3].find(function(v, i, a) { seen.push(v + ':' + i + ':' + (a.length === 3) + ':' + (this.tag === 7)); return v === 2; }, {tag: 7}); found === 2 && seen.join(',') === '1:0:true:true,2:1:true:true'",
            "[10, 20, 30].findIndex(function(v) { return v === 20 }) === 1",
            "[10, 20, 30].findIndex(function() { return false }) === -1",
            "[10, 20, 30].find(function() { return false }) === undefined",
            "var hole = [1, 2, 3]; delete hole[1]; var walked = []; hole.find(function(v) { walked.push(v); return false }); walked.join(',') === '1,,3'",
            "hole.at(1) === undefined && hole.at(0) === 1 && hole.at(-1) === 3",
            "[].some(function() { return true }) === false",
            "[].every(function() { return false }) === true",
            "[1, 2].some(function(v) { return v === 2 }) === true",
            "[1, 2].every(function(v) { return v > 0 }) === true",
            "[1, 2].every(function(v) { return v > 1 }) === false",
            "[10, 20, 30].at(0) === 10 && [10, 20, 30].at(-1) === 30",
            "[10, 20, 30].at(3) === undefined && [10, 20, 30].at(-4) === undefined",
            "[10, 20, 30].at(NaN) === 10 && [10, 20, 30].at(Infinity) === undefined && [10, 20, 30].at(-Infinity) === undefined",
            "var visits = 0; [1, 2, 3].some(function(v) { visits++; return v === 1 }) === true && visits === 1",
            "Array.prototype.find.call({0: 'a', 1: 'b', length: 2}, function(v) { return v === 'b' }) === 'b'",
            "Array.prototype.at.call({0: 'z', length: 1}, -1) === 'z'",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_throws(&mut realm, "[].find(1)", "TypeError")?;
        assert_throws(&mut realm, "[].every(1)", "TypeError")?;
        assert_throws(
            &mut realm,
            "Array.prototype.at.call(undefined, 0)",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn array_flat_and_flat_map() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §23.1.3.13 `flat` and §23.1.3.14 `flatMap`.
        for source in [
            "[1, [2, [3]]].flat().length === 3 && [1, [2, [3]]].flat()[0] === 1 && [1, [2, [3]]].flat()[1] === 2 && [1, [2, [3]]].flat()[2][0] === 3",
            "[1, [2, [3, [4]]]].flat(2).length === 4 && [1, [2, [3, [4]]]].flat(2)[2] === 3 && [1, [2, [3, [4]]]].flat(2)[3][0] === 4",
            "[1, [2, [3, [4]]]].flat(Infinity).join(',') === '1,2,3,4'",
            "var hole = [1, 2, 3]; delete hole[1]; hole.flat().join(',') === '1,3' && hole.flat(0).join(',') === '1,3'",
            "[1, [2]].flat(0).length === 2 && Array.isArray([1, [2]].flat(0)[1]) && [1, [2]].flat(0)[1][0] === 2",
            "[1, [2]].flat(-1)[1][0] === 2 && [1, [2]].flat(NaN)[1][0] === 2 && [1, [2]].flat(1.9).join(',') === '1,2'",
            "[].flat().length === 0",
            "var box = {id: 1}; [box, [box]].flat()[0] === box && [box, [box]].flat()[1] === box",
            "[1, 2].flatMap(function(v, i, a) { return [v, i, a.length]; }).join(',') === '1,0,2,2,1,2'",
            "[1].flatMap(function(v) { return [this.tag, v]; }, {tag: 7}).join(',') === '7,1'",
            "[1, 2].flatMap(function(v) { return [[v]]; }).length === 2 && [1, 2].flatMap(function(v) { return [[v]]; })[1][0] === 2",
            "Array.prototype.flat.call({0: [1, 2], 1: 3, length: 2}).join(',') === '1,2,3'",
            "var cycle = [1]; cycle.push(cycle); var once = cycle.flat(); once.length === 3 && once[0] === 1 && once[1] === 1 && once[2] === cycle",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_throws(&mut realm, "[].flatMap(1)", "TypeError")?;
        assert_throws(
            &mut realm,
            "Array.prototype.flat.call(undefined)",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var loop = [1]; loop.push(loop); loop.flat(Infinity)",
            "RangeError",
        )?;
        Ok(())
    }

    #[test]
    fn weak_map_constructor_methods_and_symbols() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §24.3.1–§24.3.3.
        for source in [
            "typeof WeakMap === 'function'",
            "WeakMap.length === 0",
            "WeakMap.prototype.delete.length === 1",
            "WeakMap.prototype.get.length === 1",
            "WeakMap.prototype.getOrInsert.length === 2",
            "WeakMap.prototype.getOrInsertComputed.length === 2",
            "WeakMap.prototype.has.length === 1",
            "WeakMap.prototype.set.length === 2",
            "WeakMap.prototype[Symbol.toStringTag] === 'WeakMap'",
            "Object.getPrototypeOf(WeakMap.prototype) === Object.prototype",
            "WeakMap.prototype.constructor === WeakMap",
            "Object.getPrototypeOf(new WeakMap()) === WeakMap.prototype",
            "new WeakMap(null).has({}) === false",
            "new WeakMap(undefined).delete({}) === false",
            "var empty = new WeakMap(); empty.size === undefined && empty.clear === undefined && empty.forEach === undefined && empty[Symbol.iterator] === undefined",
            "var key = {}; var other = {}; var payload = {n: 4}; var wm = new WeakMap(); wm.set(key, payload) === wm && wm.get(key) === payload && wm.get(other) === undefined && wm.has(key) && wm.has(other) === false",
            "wm.set(key, 2) === wm && wm.get(key) === 2 && wm.delete(key) === true && wm.delete(key) === false && wm.has(key) === false && wm.get(key) === undefined",
            "var boxed = new String('a'); var strings = new WeakMap(); strings.set(boxed, 1); strings.get(boxed) === 1 && strings.get('a') === undefined && strings.get(new String('a')) === undefined",
            "var left = new WeakMap(); var right = new WeakMap(); var shared = {}; left.set(shared, 1); right.set(shared, 2); left.get(shared) === 1 && right.get(shared) === 2",
            "var fresh = {}; var seeded = new WeakMap([[fresh, 7], [fresh, 8]]); seeded.get(fresh) === 8",
            "var sym = Symbol('a'); var symbols = new WeakMap(); symbols.set(sym, 1); symbols.set(Symbol.iterator, 2); symbols.get(sym) === 1 && symbols.get(Symbol('a')) === undefined && symbols.get(Symbol.iterator) === 2 && symbols.delete(sym) === true && symbols.has(sym) === false && symbols.get(Symbol.iterator) === 2",
            "var held = {}; var plain = new WeakMap(); plain.get(1) === undefined && plain.has('a') === false && plain.delete(null) === false && plain.delete(undefined) === false && plain.get(Symbol.for('reg')) === undefined && plain.has(Symbol.for('reg')) === false && plain.delete(Symbol.for('reg')) === false && plain.has(held) === false",
            "var inserted = {}; var map = new WeakMap(); map.getOrInsert(inserted, 'old') === 'old' && map.getOrInsert(inserted, 'new') === 'old' && map.get(inserted) === 'old'",
            "var computed = {}; var calls = 0; var map = new WeakMap(); map.getOrInsertComputed(computed, function(key) { calls++; return key === computed ? 'computed' : 'wrong'; }) === 'computed' && calls === 1 && map.getOrInsertComputed(computed, function() { calls++; return 'no'; }) === 'computed' && calls === 1",
            "var replaced = {}; var map = new WeakMap(); var got = map.getOrInsertComputed(replaced, function(key) { map.set(key, 'kept'); return 'computed'; }); got === 'computed' && map.get(replaced) === 'computed'",
            "var revived = {}; var map = new WeakMap(); var got = map.getOrInsertComputed(revived, function(key) { map.set(key, 'temp'); map.delete(key); return 'fresh'; }); got === 'fresh' && map.get(revived) === 'fresh'",
            "var inside = {}; var map = new WeakMap(); var threw = false; try { map.getOrInsertComputed(inside, function(key) { map.set(key, 'inside'); throw new TypeError('x'); }); } catch (e) { threw = e instanceof TypeError; } threw && map.get(inside) === 'inside'",
            "var absent = {}; var map = new WeakMap(); var threw = false; try { map.getOrInsertComputed(absent, function() { throw new TypeError('x'); }); } catch (e) { threw = e instanceof TypeError; } threw && map.has(absent) === false",
            "class Sub extends WeakMap {} var subKey = {}; var sub = new Sub([[subKey, 3]]); sub instanceof Sub && sub instanceof WeakMap && sub.get(subKey) === 3 && Object.getPrototypeOf(sub) === Sub.prototype",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(&mut realm, "Object.prototype.toString.call(new WeakMap())")?,
            "[object WeakMap]"
        );
        for source in [
            "WeakMap()",
            "new WeakMap([1])",
            "new WeakMap([[1, 2]])",
            "new WeakMap().set(1, 2)",
            "new WeakMap().set(Symbol.for('no'), 1)",
            "new WeakMap().getOrInsert('a', 1)",
            "new WeakMap().getOrInsertComputed(null, function() { return 1 })",
            "new WeakMap().getOrInsertComputed({}, 1)",
            "WeakMap.prototype.set.call({}, {}, 1)",
            "WeakMap.prototype.get.call(1, {})",
            "WeakMap.prototype.has.call(null, {})",
            "WeakMap.prototype.delete.call(undefined, {})",
            "WeakMap.prototype.getOrInsert.call(new Map(), {}, 1)",
            "WeakMap.prototype.getOrInsertComputed.call('x', {}, function() { return 1 })",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        assert_eq!(
            eval(
                &mut realm,
                "var closed = false; var iterable = {}; iterable[Symbol.iterator] = function() { return { next: function() { return { done: false, value: 1 }; }, return: function() { closed = true; return { done: true }; } }; }; var threw = false; try { new WeakMap(iterable); } catch (e) { threw = e instanceof TypeError; } threw && closed",
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var closed = false; var src = {}; src[Symbol.iterator] = function() { return { next: function() { return { done: false, value: [{}, 1] }; }, return: function() { closed = true; return { done: true }; } }; }; class Bad extends WeakMap { set() { throw new TypeError('adder'); } } var threw = false; try { new Bad(src); } catch (e) { threw = e instanceof TypeError; } threw && closed",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn weak_map_collects_dead_keys_and_keeps_chains() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var wm = new WeakMap(); var keep = {id: 'keep'}; var kept = {n: 1}; wm.set(keep, kept);",
        )?;
        eval(
            &mut realm,
            "for (var i = 0; i < 30; i++) { var deadKey = {i: i}; var deadVal = {i: i}; wm.set(deadKey, deadVal); } deadKey = null; deadVal = null;",
        )?;
        let with_dead = realm.live_cell_count();
        // Bootstrap fills the nursery, so these keys are old-space. Minor GC does not sweep them.
        realm.collect_major()?;
        let after = realm.live_cell_count();
        let dropped = with_dead.saturating_sub(after);
        assert!(
            dropped >= 60,
            "dead WeakMap keys stayed allocated: {with_dead} -> {after}"
        );
        assert_eq!(
            eval(
                &mut realm,
                "wm.get(keep) === kept && kept.n === 1 && wm.has(keep)"
            )?,
            "true"
        );

        eval(
            &mut realm,
            "var k1 = {id: 'k1'}; var chainA = new WeakMap(); var chainB = new WeakMap(); var k2 = {id: 'k2'}; var payload = {n: 1}; chainA.set(k1, k2); chainB.set(k2, payload); k2 = null; payload = null;",
        )?;
        realm.collect_major()?;
        assert_eq!(
            eval(
                &mut realm,
                "chainA.get(k1).id === 'k2' && chainB.get(chainA.get(k1)).n === 1",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn weak_map_snapshot_restores_entries_and_separate_maps() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(&mut realm, "let plain = {a: 1}; let n = 41n;")?;
        let before = realm.snapshot()?;
        eval(&mut realm, "plain = {a: 2}; n = 1n;")?;
        realm.restore(&before)?;
        assert_eq!(eval(&mut realm, "plain.a")?, "1");
        assert_eq!(eval(&mut realm, "n + 1n")?, "42");
        assert_eq!(eval(&mut realm, "typeof WeakMap")?, "function");
        assert_eq!(eval(&mut realm, "new WeakMap().has({})")?, "false");

        eval(
            &mut realm,
            "let key = {id: 'k'}; let box = {id: 'box'}; let sym = Symbol('s'); let wm = new WeakMap(); let other = new WeakMap(); wm.set(key, 99n); wm.set(box, {n: 7}); wm.set(sym, 1); wm.set(Symbol.iterator, 2); other.set(key, 5);",
        )?;
        let saved = realm.snapshot()?;
        eval(
            &mut realm,
            "wm.delete(key); wm.delete(sym); wm.delete(box); key = {}; box = {}; other = new WeakMap();",
        )?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        assert_eq!(
            eval(&mut realm, "wm.get(key) === 99n && key.id === 'k'")?,
            "true"
        );
        assert_eq!(
            eval(&mut realm, "wm.get(box).n === 7 && box.id === 'box'")?,
            "true"
        );
        assert_eq!(eval(&mut realm, "wm.get(sym) === 1")?, "true");
        assert_eq!(eval(&mut realm, "wm.get(Symbol.iterator) === 2")?, "true");
        assert_eq!(
            eval(&mut realm, "other.get(key) === 5 && wm.get(key) === 99n")?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "let again = new WeakMap(); again.set(key, 4); again.get(key) === 4 && wm.get(key) === 99n && other.get(key) === 5 && wm.get(box).n === 7",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn weak_set_constructor_methods_and_symbols() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §24.4.1–§24.4.3.
        for source in [
            "typeof WeakSet === 'function'",
            "WeakSet.length === 0",
            "WeakSet.prototype.add.length === 1",
            "WeakSet.prototype.delete.length === 1",
            "WeakSet.prototype.has.length === 1",
            "WeakSet.prototype[Symbol.toStringTag] === 'WeakSet'",
            "Object.getPrototypeOf(WeakSet.prototype) === Object.prototype",
            "WeakSet.prototype.constructor === WeakSet",
            "Object.getPrototypeOf(new WeakSet()) === WeakSet.prototype",
            "new WeakSet(null).has({}) === false",
            "new WeakSet(undefined).delete({}) === false",
            "var empty = new WeakSet(); empty.size === undefined && empty.clear === undefined && empty.forEach === undefined && empty[Symbol.iterator] === undefined",
            "var a = {}; var b = {}; var ws = new WeakSet(); ws.add(a) === ws && ws.add(a).add(b) === ws && ws.has(a) && ws.has(b) && ws.has({}) === false",
            "ws.delete(a) === true && ws.delete(a) === false && ws.has(a) === false && ws.has(b)",
            "var boxed = new String('a'); var strings = new WeakSet(); strings.add(boxed); strings.has(boxed) && strings.has('a') === false && strings.has(new String('a')) === false",
            "var shared = {}; var left = new WeakSet(); var right = new WeakSet(); var map = new WeakMap(); left.add(shared); right.add(shared); map.set(shared, 1); left.delete(shared); left.has(shared) === false && right.has(shared) && map.get(shared) === 1",
            "var one = {}; var two = {}; var seeded = new WeakSet([one, one, two]); seeded.has(one) && seeded.has(two)",
            "var sym = Symbol('a'); var symbols = new WeakSet(); symbols.add(sym); symbols.add(Symbol.iterator); symbols.has(sym) && symbols.has(Symbol('a')) === false && symbols.has(Symbol.iterator) && symbols.delete(sym) === true && symbols.has(sym) === false && symbols.has(Symbol.iterator)",
            "var held = {}; var plain = new WeakSet(); plain.has(1) === false && plain.has('a') === false && plain.delete(null) === false && plain.delete(undefined) === false && plain.has(Symbol.for('reg')) === false && plain.delete(Symbol.for('reg')) === false && plain.has(held) === false",
            "class Sub extends WeakSet {} var subKey = {}; var sub = new Sub([subKey]); sub instanceof Sub && sub instanceof WeakSet && sub.has(subKey) && Object.getPrototypeOf(sub) === Sub.prototype",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(&mut realm, "Object.prototype.toString.call(new WeakSet())")?,
            "[object WeakSet]"
        );
        for source in [
            "WeakSet()",
            "new WeakSet([1])",
            "var ws = new WeakSet(); ws.add(1)",
            "var ws = new WeakSet(); ws.add(Symbol.for('no'))",
            "WeakSet.prototype.add.call({}, {})",
            "WeakSet.prototype.add.call(1, {})",
            "WeakSet.prototype.has.call(1, 1)",
            "WeakSet.prototype.delete.call(1, 1)",
            "WeakSet.prototype.add.call(null, {})",
            "WeakSet.prototype.has.call(undefined, {})",
            "WeakSet.prototype.delete.call(new Map(), {})",
            "WeakSet.prototype.add.call('x', {})",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        assert_eq!(
            eval(
                &mut realm,
                "var closed = false; var src = {}; src[Symbol.iterator] = function() { return { next: function() { return { done: false, value: 1 }; }, return: function() { closed = true; return { done: true }; } }; }; var threw = false; try { new WeakSet(src); } catch (e) { threw = e instanceof TypeError; } threw && closed",
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var closed = false; var src = {}; src[Symbol.iterator] = function() { return { next: function() { return { done: false, value: {} }; }, return: function() { closed = true; return { done: true }; } }; }; class Bad extends WeakSet { add() { throw new TypeError('adder'); } } var threw = false; try { new Bad(src); } catch (e) { threw = e instanceof TypeError; } threw && closed",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn weak_set_collects_dead_values() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var ws = new WeakSet(); var keep = {id: 'keep'}; ws.add(keep);",
        )?;
        eval(
            &mut realm,
            "for (var i = 0; i < 30; i++) { var dead = {i: i}; ws.add(dead); } dead = null;",
        )?;
        let with_dead = realm.live_cell_count();
        // Bootstrap fills the nursery, so these members are old-space. Minor GC does not sweep them.
        realm.collect_major()?;
        let after = realm.live_cell_count();
        let dropped = with_dead.saturating_sub(after);
        assert!(
            dropped >= 30,
            "dead WeakSet values stayed allocated: {with_dead} -> {after}"
        );
        assert_eq!(
            eval(&mut realm, "ws.has(keep) && keep.id === 'keep'")?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn weak_set_snapshot_restores_members_and_separate_sets() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(&mut realm, "let plain = {a: 1}; let n = 41n;")?;
        let before = realm.snapshot()?;
        eval(&mut realm, "plain = {a: 2}; n = 1n;")?;
        realm.restore(&before)?;
        assert_eq!(eval(&mut realm, "plain.a")?, "1");
        assert_eq!(eval(&mut realm, "n + 1n")?, "42");
        assert_eq!(eval(&mut realm, "typeof WeakSet")?, "function");
        assert_eq!(eval(&mut realm, "new WeakSet().has({})")?, "false");

        eval(
            &mut realm,
            "let key = {id: 'k'}; let sym = Symbol('s'); let ws = new WeakSet(); let other = new WeakSet(); ws.add(key); ws.add(sym); ws.add(Symbol.iterator); other.add(key);",
        )?;
        let saved = realm.snapshot()?;
        eval(
            &mut realm,
            "ws.delete(key); ws.delete(sym); key = {}; other = new WeakSet();",
        )?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        assert_eq!(
            eval(
                &mut realm,
                "ws.has(key) && key.id === 'k' && other.has(key)"
            )?,
            "true"
        );
        assert_eq!(eval(&mut realm, "ws.has(sym)")?, "true");
        assert_eq!(eval(&mut realm, "ws.has(Symbol.iterator)")?, "true");
        assert_eq!(
            eval(
                &mut realm,
                "let again = new WeakSet(); again.add(key); again.has(key) && ws.has(key) && other.has(key) && ws.has(sym)",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn typed_arrays_cover_endian_bigint_clamp_and_views() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §23.2 and §25.1. Typed arrays are little-endian.
        for source in [
            "typeof Uint8Array === 'function' && Uint8Array.BYTES_PER_ELEMENT === 1 && BigInt64Array.BYTES_PER_ELEMENT === 8",
            "Uint8Array.prototype.BYTES_PER_ELEMENT === 1 && Object.getPrototypeOf(Uint8Array.prototype) !== Object.prototype",
            "typeof Uint8Array.prototype.map === 'function' && typeof Uint8Array.prototype.filter === 'function' && typeof Uint8Array.prototype.reduce === 'function' && typeof Uint8Array.prototype.reduceRight === 'function' && typeof Uint8Array.prototype.sort === 'function' && typeof Uint8Array.prototype.find === 'function' && typeof Uint8Array.prototype.findIndex === 'function' && typeof Uint8Array.prototype.some === 'function' && typeof Uint8Array.prototype.every === 'function' && typeof Uint8Array.from === 'function' && typeof Uint8Array.of === 'function' && Uint8Array.prototype.map.length === 1 && Uint8Array.from.length === 1 && Uint8Array.of.length === 0",
            "var keyed = new Uint8Array([10, 20, 30]); var ks = []; for (const k of keyed.keys()) ks.push(k); var es = []; for (const e of keyed.entries()) es.push(e[0] + ':' + e[1]); ks.join(',') === '0,1,2' && es.join(',') === '0:10,1:20,2:30'",
            "var detached = new Uint8Array([1, 2]); var cursor = detached.keys(); var first = cursor.next().value; detached.buffer.transfer(); var threw = false; try { cursor.next(); } catch (e) { threw = e instanceof TypeError; } var created = false; try { detached.entries(); } catch (e) { created = e instanceof TypeError; } first === 0 && threw && created",
            "typeof SharedArrayBuffer === 'function' && typeof Atomics === 'object'",
            "var sabt = new SharedArrayBuffer(16); var sia = new Int32Array(sabt); Atomics.store(sia, 0, 40) === 40 && Atomics.add(sia, 0, 2) === 40 && Atomics.load(sia, 0) === 42 && Object.prototype.toString.call(sabt) === '[object SharedArrayBuffer]'",
            "Array.isArray(new Uint8Array(1)) === false && Array.isArray([])",
            "var u32 = new Uint32Array([0x04030201]); var bytes = new Uint8Array(u32.buffer); bytes[0] === 1 && bytes[1] === 2 && bytes[2] === 3 && bytes[3] === 4",
            "var shared = new ArrayBuffer(4); var left = new Uint8Array(shared); var right = new Uint8Array(shared); left[0] = 7; right[0] === 7",
            "var original = new Uint8Array([1, 2, 3, 4]); var view = original.subarray(1, 3); view[0] = 9; var copy = original.slice(1, 3); copy[0] = 1; original[1] === 9 && copy[0] === 1 && copy.buffer !== original.buffer",
            "var filled = new Uint8Array(4); filled.set([1, 2], 1); filled[0] === 0 && filled[1] === 1 && filled[2] === 2 && filled[3] === 0",
            "var overlap = new Uint8Array([1, 2, 3, 4]); overlap.set(overlap.subarray(1), 0); overlap[0] === 2 && overlap[1] === 3 && overlap[2] === 4 && overlap[3] === 4",
            "var clamped = new Uint8ClampedArray(4); clamped[0] = 300; clamped[1] = -5; clamped[2] = 1.5; clamped[3] = 2.5; clamped[0] === 255 && clamped[1] === 0 && clamped[2] === 2 && clamped[3] === 2",
            "var nan = new Float64Array([NaN, 1, 0]); nan.indexOf(NaN) === -1 && nan.includes(NaN) && nan.indexOf(-0) === 2 && nan.includes(-0)",
            "new Uint8Array([1, 2, 3]).join('-') === '1-2-3' && new Uint8Array([1, 2, 3]).at(-1) === 3",
            "var reversed = new Uint8Array([1, 2, 3]); reversed.reverse() === reversed && reversed[0] === 3 && reversed[2] === 1",
            "var summed = 0; new Uint8Array([1, 2, 3]).forEach(function(value) { summed += value; }); summed === 6",
            "var cursor = new Uint8Array([4, 5]).values(); cursor.next().value === 4 && cursor.next().value === 5 && cursor.next().done === true",
            "new Uint8Array([4, 5])[Symbol.iterator] === Uint8Array.prototype.values",
            "var listed = { 0: 4, 1: 5, length: 2 }; var fromList = new Uint8Array(listed); fromList[0] === 4 && fromList[1] === 5 && fromList.length === 2",
            "var walked = 0; var iterable = {}; iterable[Symbol.iterator] = function() { var data = [9, 8]; return { next: function() { if (walked >= data.length) return { done: true }; return { done: false, value: data[walked++] }; } }; }; var fromIter = new Uint8Array(iterable); fromIter[0] === 9 && fromIter[1] === 8 && fromIter.length === 2",
            "var indexed = new Uint8Array([1]); indexed[0] === 1 && indexed['-0'] === undefined && indexed.hasOwnProperty('-0') === false && ('1.5' in indexed) === false",
            "indexed['1.5'] = 3; indexed.hasOwnProperty('1.5') === false && indexed[1] === undefined",
            "delete indexed[0] === false && indexed[0] === 1 && delete indexed[3] === true",
            // Spec: IntegerIndexedElementGet and the byte accessors treat a
            // detached backing buffer as out-of-bounds — reads are undefined
            // and lengths are +0, never throws.
            "var detached = new ArrayBuffer(4); var view = new Uint8Array(detached); detached.transfer(); view[0] === undefined && view.length === 0 && view.byteLength === 0 && view.byteOffset === 0",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(
                &mut realm,
                "Object.prototype.toString.call(new Uint8Array())"
            )?,
            "[object Uint8Array]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "Object.prototype.toString.call(new ArrayBuffer(1))"
            )?,
            "[object ArrayBuffer]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "Object.prototype.toString.call(new DataView(new ArrayBuffer(1)))"
            )?,
            "[object DataView]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "new BigUint64Array(new BigInt64Array([-1n]).buffer)[0]"
            )?,
            "18446744073709551615"
        );
        assert_eq!(
            eval(
                &mut realm,
                "new BigInt64Array(new BigUint64Array([9223372036854775808n]).buffer)[0]"
            )?,
            "-9223372036854775808"
        );
        for source in [
            "ArrayBuffer(8)",
            "Uint8Array(8)",
            "DataView(new ArrayBuffer(8))",
            "new Uint8Array(new BigInt64Array(1))",
            "new BigInt64Array(new Uint8Array(8))",
            "var wide = new Uint8Array(new ArrayBuffer(4, { maxByteLength: 16 }), 0, 4); wide[0] = 1n",
            "'use strict'; delete new Uint8Array([1])[0]",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        for source in [
            "new Int16Array(new ArrayBuffer(4), 1)",
            "new Uint8Array(new ArrayBuffer(4, { maxByteLength: 16 }), 0, 17)",
        ] {
            assert_throws(&mut realm, source, "RangeError")?;
        }
        Ok(())
    }

    #[test]
    fn typed_array_map_filter_reduce_sort_find_from_of() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §23.2.2.1, §23.2.2.2, §23.2.3.8, §23.2.3.10–§23.2.3.12,
        // §23.2.3.22–§23.2.3.24, §23.2.3.27–§23.2.3.30, and §23.2.4.8.
        for source in [
            "var src = new Uint8Array([1, 2, 3]); var out = src.map(function(v) { return v * 2; }); out.join(',') === '2,4,6' && src.join(',') === '1,2,3' && out !== src",
            "var seen = ''; new Uint8Array([7]).map(function(v, i, a) { seen = v + ',' + i + ',' + a.length; return v; }); seen === '7,0,1'",
            "new Uint8Array([1, 2, 3, 4]).filter(function(v) { return v % 2 === 0; }).join(',') === '2,4'",
            "new Uint8Array([1, 2, 3]).reduce(function(a, b) { return a + b; }) === 6",
            "new Uint8Array([1, 2]).reduce(function(a, b) { return a + b; }, 10) === 13",
            "new Uint8Array().reduce(function(a, b) { return a + b; }, undefined) === undefined",
            "var order = []; new Uint8Array([1, 2, 3]).reduceRight(function(acc, v) { order.push(v); return acc; }, 0); order.join(',') === '3,2,1'",
            "new Uint8Array([3, 1, 2]).sort().join(',') === '1,2,3'",
            "new Uint8Array([1, 3, 2]).sort(function(a, b) { return b - a; }).join(',') === '3,2,1'",
            "new Float64Array([NaN, 2, NaN, 1]).sort().join(',') === '1,2,NaN,NaN'",
            "var zeros = new Float64Array([0, -0]); zeros.sort(); 1 / zeros[0] === -Infinity && 1 / zeros[1] === Infinity",
            "var flipped = new Float64Array([-0, 0]); flipped.sort(); 1 / flipped[0] === -Infinity && 1 / flipped[1] === Infinity",
            "new BigInt64Array([10n, -2n, 3n]).sort().join(',') === '-2,3,10'",
            "var stable = new Uint8Array([3, 1, 2]); var calls = 0; var threw = false; try { stable.sort(function() { calls++; throw new TypeError('stop'); }); } catch (e) { threw = e instanceof TypeError; } threw && calls === 1 && stable.join(',') === '3,1,2'",
            "new Uint8Array([1, 2, 3]).find(function(v) { return v > 1; }) === 2",
            "new Uint8Array([1, 2, 3]).find(function(v) { return v > 9; }) === undefined",
            "new Uint8Array([1, 2, 3]).find(function(v) { return v > this.limit; }, { limit: 2 }) === 3",
            "new Uint8Array([1, 2, 3]).findIndex(function(v) { return v > 1; }) === 1",
            "new Uint8Array([1, 2, 3]).findIndex(function(v) { return v > 9; }) === -1",
            "new Uint8Array([1, 2, 3]).some(function(v) { return v > 2; }) === true && new Uint8Array([1, 2, 3]).every(function(v) { return v > 0; }) === true && new Uint8Array([1, 2, 3]).every(function(v) { return v > 1; }) === false",
            "new Uint8Array().some(function() { return true; }) === false && new Uint8Array().every(function() { return false; }) === true",
            "Uint8Array.from([1, 2, 3])[2] === 3",
            "Uint8Array.from([1, 2, 3], function(v) { return v * 2; }).join(',') === '2,4,6'",
            "var args = 0; Uint8Array.from([7], function() { args = arguments.length; return 7; }); args === 2",
            "Uint8Array.from([1], function() { return this.n; }, { n: 9 })[0] === 9",
            "Uint8Array.from({ 0: 4, 1: 5, length: 2 }).join(',') === '4,5'",
            "Uint8Array.of(1, 2, 3).join(',') === '1,2,3' && Uint8Array.of().length === 0",
            "BigUint64Array.of(1n)[0] === 1n",
            "new BigInt64Array([1n, 2n]).map(function(v) { return v * 3n; })[1] === 6n",
            "class U extends Uint8Array {} var mapped = new U([1, 2]).map(function(v) { return v + 1; }); mapped instanceof U && mapped[0] === 2 && mapped.length === 2",
            "U.from([4, 5]) instanceof U && U.from([4, 5])[1] === 5 && U.of(7)[0] === 7",
            "var base = new U([1, 2, 3, 4]); base.slice(1, 3) instanceof U && base.subarray(1, 2) instanceof U && base.slice(1, 3).constructor === U && base.slice().buffer !== base.buffer && base.subarray(1, 3).buffer === base.buffer",
            "var reads = 0; var bag = [1]; bag[Symbol.iterator] = function() { reads++; return { next: function() { return { done: true }; } }; }; var blocked = false; try { Uint8Array.from.call({}, bag); } catch (e) { blocked = e instanceof TypeError; } blocked && reads === 0",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        for source in [
            "new Uint8Array().reduce(function(a, b) { return a + b; })",
            "new Uint8Array([1]).map(1)",
            "var untouched = new Uint8Array([3, 1]); untouched.sort(1)",
            "new Uint8Array([1, 2]).map(function() { return 1n; })",
            "BigInt64Array.from([1])",
            "Uint8Array.from(new BigInt64Array([1n]))",
            "var detached = new Uint8Array([1]); detached.buffer.transfer(); detached.map(function(v) { return v; })",
            "var grow = new ArrayBuffer(4, { maxByteLength: 16 }); var oob = new Uint8Array(grow, 0, 4); grow.resize(2); oob.map(function(v) { return v; })",
            "class Short extends Uint8Array { constructor() { super(0); } } var sample = new Uint8Array([1, 2]); sample.constructor = Short; sample.map(function(v) { return v; })",
            "Uint8Array.from.call(1, [1])",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        assert_eq!(
            eval(
                &mut realm,
                "var kept = new Uint8Array([3, 1, 2]); var failed = false; try { kept.sort(1); } catch (e) { failed = e instanceof TypeError; } failed && kept.join(',')",
            )?,
            "3,1,2"
        );
        Ok(())
    }

    #[test]
    fn typed_array_find_last_copy_within_and_change_by_copy() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §23.2.3.6, §23.2.3.13, §23.2.3.14, §23.2.3.20,
        // §23.2.3.32, §23.2.3.33, §23.2.3.36, and §23.2.4.2.
        for source in [
            "new Uint8Array([1, 2, 3, 2]).findLast(function(v) { return v === 2; }) === 2",
            "new Uint8Array([1, 2, 3]).findLast(function(v) { return v > 9; }) === undefined",
            "new Uint8Array([1, 2, 3, 2]).findLastIndex(function(v) { return v === 2; }) === 3",
            "new Uint8Array([1, 2, 3]).findLastIndex(function(v) { return v > 9; }) === -1",
            "new Uint8Array().findLast(function() { return true; }) === undefined && new Uint8Array().findLastIndex(function() { return true; }) === -1",
            "new Uint8Array([1, 2, 3, 2]).lastIndexOf(2) === 3 && new Uint8Array([1, 2, 1]).lastIndexOf(1, 0) === 0 && new Uint8Array([1, 2, 1]).lastIndexOf(1, 99) === 2",
            "new Uint8Array([1, 2, 1]).lastIndexOf(1, -1) === 2 && new Uint8Array([7, 7]).lastIndexOf(7, -Infinity) === -1 && new Float64Array([1, NaN]).lastIndexOf(NaN) === -1",
            "new Float64Array([1, -0]).lastIndexOf(0) === 1 && new Float64Array([-0, 1]).lastIndexOf(-0) === 0",
            "var overlap = new Uint8Array([1, 2, 3, 4]); overlap.copyWithin(1, 0); overlap.join(',') === '1,1,2,3'",
            "var forward = new Uint8Array([1, 2, 3, 4, 5]); forward.copyWithin(0, 3); forward.join(',') === '4,5,3,4,5'",
            "var windowed = new Uint8Array([1, 2, 3, 4, 5]); windowed.copyWithin(3, 0, 2); windowed.join(',') === '1,2,3,1,2'",
            "var src = new Uint8Array([1, 2, 3]); var rev = src.toReversed(); rev.join(',') === '3,2,1' && src.join(',') === '1,2,3' && rev.buffer !== src.buffer",
            "class U extends Uint8Array {} var branded = new U([1, 2, 3]); branded.toReversed() instanceof Uint8Array && branded.toReversed() instanceof U === false && branded.toReversed().constructor === Uint8Array && branded.toSorted().constructor === Uint8Array && branded.with(0, 9).constructor === Uint8Array",
            "var unsorted = new Uint8Array([3, 1, 2]); var sorted = unsorted.toSorted(); sorted.join(',') === '1,2,3' && unsorted.join(',') === '3,1,2'",
            "new Uint8Array([1, 3, 2]).toSorted(function(a, b) { return b - a; }).join(',') === '3,2,1'",
            "var zeros = new Float64Array([0, -0]); var ordered = zeros.toSorted(); 1 / ordered[0] === -Infinity && 1 / ordered[1] === Infinity && 1 / zeros[0] === Infinity",
            "var replaced = new Uint8Array([1, 2, 3]); var next = replaced.with(1, 9); next.join(',') === '1,9,3' && replaced.join(',') === '1,2,3'",
            "new Uint8Array([1, 2, 3]).with(-1, 8).join(',') === '1,2,8' && new BigInt64Array([1n, 2n]).with(0, 5n)[0] === 5n",
            "var kept = new Uint8Array([3, 1, 2]); var failed = false; try { kept.toSorted(1); } catch (e) { failed = e instanceof TypeError; } failed && kept.join(',') === '3,1,2'",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        for source in [
            "new Uint8Array([1]).findLast(1)",
            "new Uint8Array([1]).toSorted(1)",
            "new Uint8Array([1]).with(0, 1n)",
            "var detached = new Uint8Array([1, 2]); detached.buffer.transfer(); detached.toReversed()",
            "var detachedCopy = new Uint8Array([1, 2, 3]); detachedCopy.buffer.transfer(); detachedCopy.copyWithin(0, 1)",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        for source in [
            "new Uint8Array([1, 2, 3]).with(3, 1)",
            "new Uint8Array([1, 2, 3]).with(-4, 1)",
            "new Uint8Array().with(0, 1)",
        ] {
            assert_throws(&mut realm, source, "RangeError")?;
        }
        Ok(())
    }

    #[test]
    fn resizable_buffers_data_view_and_transfer() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §25.1.2 (resizable ArrayBuffer) and §25.3 (DataView).
        for source in [
            "var buffer = new ArrayBuffer(4, { maxByteLength: 16 }); buffer.byteLength === 4 && buffer.maxByteLength === 16 && buffer.resizable === true && buffer.detached === false",
            "var auto = new Uint8Array(buffer); var fixed = new Uint8Array(buffer, 0, 2); auto.length === 4 && fixed.length === 2 && fixed.byteOffset === 0",
            "buffer.resize(8); auto.length === 8 && fixed.length === 2 && auto.byteLength === 8 && fixed.byteLength === 2",
            "buffer.resize(2); auto.length === 2 && fixed.length === 2",
            "buffer.resize(0); auto.length === 0 && fixed.length === 0 && fixed.byteOffset === 0",
            "buffer.resize(4); fixed.length === 2 && fixed.byteOffset === 0 && auto.length === 4",
            "buffer.resize(8); var oob = new Uint8Array(buffer, 0, 8); buffer.resize(4); oob.length === 0; oob[0] = 1; buffer.resize(8); oob.length === 8 && oob[0] === 0",
            "var raw = new ArrayBuffer(4); var view = new DataView(raw); view.setUint32(0, 0x04030201); var big = new Uint8Array(raw); big[0] === 4 && big[1] === 3 && big[2] === 2 && big[3] === 1",
            "view.setUint32(0, 0x04030201, true); big[0] === 1 && big[1] === 2 && big[2] === 3 && big[3] === 4 && view.getUint32(0, true) === 0x04030201",
            "var growable = new ArrayBuffer(4, { maxByteLength: 16 }); var data = new DataView(growable, 4); data.byteLength === 0 && data.byteOffset === 4; growable.resize(12); data.byteLength === 8 && data.byteOffset === 4",
            "ArrayBuffer.isView(new Uint8Array(raw)) && ArrayBuffer.isView(view) && ArrayBuffer.isView(raw) === false && ArrayBuffer.isView([]) === false",
            "var source = new ArrayBuffer(4); var old = new Uint8Array(source); old[0] = 9; var moved = source.transfer(); source.detached === true && new Uint8Array(moved)[0] === 9 && moved.byteLength === 4",
            "new ArrayBuffer(4).transfer(8).byteLength === 8",
            "new ArrayBuffer(4).transferToFixedLength().resizable === false",
            "new ArrayBuffer(4).slice(1, 3).byteLength === 2 && new ArrayBuffer(4).slice(1, 3).resizable === false",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        // Spec: §25.1.5.1 — the byteLength accessor returns +0 for detached
        // buffers rather than throwing.
        assert_eq!(
            eval(
                &mut realm,
                "var source = new ArrayBuffer(4); var old = new Uint8Array(source); source.transfer(); source.byteLength"
            )?,
            "0"
        );
        assert_throws(&mut realm, "new ArrayBuffer(4).resize(1)", "TypeError")?;
        // Construction validates the offset against the backing's current
        // length even with growth headroom (ECMA-262 §25.3.2.1 step 6), and
        // shrinking the buffer under a once-valid view makes every later
        // access a TypeError under the resizable-arraybuffer revision.
        assert_throws(
            &mut realm,
            "new DataView(new ArrayBuffer(4, { maxByteLength: 8 }), 8)",
            "RangeError",
        )?;
        assert_throws(
            &mut realm,
            "var growable = new ArrayBuffer(8, { maxByteLength: 8 }); var data = new DataView(growable, 4); growable.resize(2); data.getUint8(0)",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn shared_array_buffer_growable_and_species_semantics() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §25.2.5.4-5 — `growable` and `maxByteLength` report
        // the construction-time ceiling of a shared block; a fixed block
        // reports its byte length for both and can never grow.
        for source in [
            "var grown = new SharedArrayBuffer(4, { maxByteLength: 8 }); grown.growable === true && grown.maxByteLength === 8 && grown.byteLength === 4",
            "var fixed = new SharedArrayBuffer(4); fixed.growable === false && fixed.maxByteLength === 4",
            "var grown = new SharedArrayBuffer(4, { maxByteLength: 8 }); grown.grow(8); grown.byteLength === 8 && grown.maxByteLength === 8 && grown.growable === true",
            "var tracking = new Uint8Array(new SharedArrayBuffer(4, { maxByteLength: 8 })); tracking.buffer.grow(8); tracking.length === 8 && tracking.byteLength === 8",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        // Both accessors brand-check before reading shared metadata, so an
        // ArrayBuffer or plain object receiver is a TypeError
        // (ECMA-262 §25.2.5.4 step 3).
        assert_throws(
            &mut realm,
            "SharedArrayBuffer.prototype.growable.call(new ArrayBuffer(4))",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "Object.getOwnPropertyDescriptor(SharedArrayBuffer.prototype, 'maxByteLength').get.call({})",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "SharedArrayBuffer.prototype.maxByteLength.call(new ArrayBuffer(4))",
            "TypeError",
        )?;
        // Spec: §25.2.5.6 — a fixed block fails the resizable-slot check
        // before the new length is even converted, and a growable block
        // rejects shrink and over-ceiling requests with a RangeError.
        assert_throws(&mut realm, "new SharedArrayBuffer(4).grow(4)", "TypeError")?;
        assert_throws(
            &mut realm,
            "var growable = new SharedArrayBuffer(4, { maxByteLength: 8 }); growable.grow(9)",
            "RangeError",
        )?;
        assert_throws(
            &mut realm,
            "var growable = new SharedArrayBuffer(4, { maxByteLength: 8 }); growable.grow(2)",
            "RangeError",
        )?;
        assert_throws(
            &mut realm,
            "var growable = new SharedArrayBuffer(4, { maxByteLength: 8 }); growable.grow(-1)",
            "RangeError",
        )?;
        // Spec: §25.2.5.3 — slice negotiates SpeciesConstructor and copies
        // `[first, final)` into the produced shared block.
        assert_eq!(
            eval(
                &mut realm,
                "var source = new SharedArrayBuffer(8); var made = null; var ctor = {}; ctor[Symbol.species] = function(length) { return made = new SharedArrayBuffer(length); }; source.constructor = ctor; source.slice() === made && made.byteLength === 8"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var source = new SharedArrayBuffer(8); var seen = 0; var ctor = {}; ctor[Symbol.species] = function(length) { seen = length; return new SharedArrayBuffer(10); }; source.constructor = ctor; var out = source.slice(2, 6); seen === 4 && out.byteLength === 10"
            )?,
            "true"
        );
        // An explicit undefined end defaults to the byte length
        // (ECMA-262 §25.2.5.3 ResolveBounds).
        assert_eq!(
            eval(
                &mut realm,
                "new SharedArrayBuffer(8).slice(6, undefined).byteLength"
            )?,
            "2"
        );
        // The produced block must be a distinct, large-enough shared block:
        // an ArrayBuffer, the receiver itself, or a short block is a
        // TypeError after the species constructor ran.
        let species = |body: &str| {
            format!(
                "var source = new SharedArrayBuffer(8); var ctor = {{}}; ctor[Symbol.species] = function(length) {{ {body} }}; source.constructor = ctor; source.slice()"
            )
        };
        assert_throws(
            &mut realm,
            &species("return new ArrayBuffer(length);"),
            "TypeError",
        )?;
        assert_throws(&mut realm, &species("return source;"), "TypeError")?;
        assert_throws(
            &mut realm,
            &species("return new SharedArrayBuffer(length - 1);"),
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var source = new SharedArrayBuffer(8); source.constructor = null; source.slice()",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var source = new SharedArrayBuffer(8); var ctor = {}; ctor[Symbol.species] = {}; source.constructor = ctor; source.slice()",
            "TypeError",
        )?;
        // Spec: §23.2.5.1 step 3 — initializing a typed array from an
        // out-of-bounds fixed-length view is a TypeError, while a
        // length-tracking source copies only what the buffer still exposes.
        assert_throws(
            &mut realm,
            "var buffer = new ArrayBuffer(8, { maxByteLength: 16 }); var fixed = new Uint8Array(buffer, 0, 4); buffer.resize(2); new Uint8Array(fixed)",
            "TypeError",
        )?;
        assert_eq!(
            eval(
                &mut realm,
                "var buffer = new ArrayBuffer(8, { maxByteLength: 16 }); var track = new Uint8Array(buffer); buffer.resize(12); var copy = new Uint8Array(track); copy.length === 12 && copy.buffer.byteLength === 12"
            )?,
            "true"
        );
        // Spec: §25.2.2.1.1 — OrdinaryCreateFromConstructor runs before the
        // data block exists, so a NewTarget prototype getter throws ahead of
        // the allocation-limit RangeError.
        assert_eq!(
            eval(
                &mut realm,
                "var boom = new Error('boom'); var nt = function() {}.bind(null); Object.defineProperty(nt, 'prototype', { get: function() { throw boom; } }); try { Reflect.construct(SharedArrayBuffer, [7 * 1125899906842624], nt); false } catch (e) { e === boom }"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn array_buffer_snapshot_and_collection() -> Result<(), VmError> {
        let mut realm = realm()?;
        let before = realm.snapshot()?;
        realm.restore(&before)?;
        assert_eq!(eval(&mut realm, "typeof Uint8Array")?, "function");
        assert_eq!(eval(&mut realm, "new Uint8Array([1, 2])[1]")?, "2");

        eval(
            &mut realm,
            "let buffer = new ArrayBuffer(4, { maxByteLength: 16 }); let auto = new Uint8Array(buffer); auto[0] = 3; buffer.resize(6); let words = new Uint32Array([0x04030201]);",
        )?;
        let saved = realm.snapshot()?;
        eval(
            &mut realm,
            "buffer.resize(0); auto = null; words = new Uint32Array([0]);",
        )?;
        realm.restore(&saved)?;
        assert_eq!(
            eval(
                &mut realm,
                "buffer.byteLength === 6 && buffer.maxByteLength === 16 && buffer.resizable === true && auto.length === 6 && auto[0] === 3"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "buffer.resize(8); auto.length === 8 && auto[0] === 3"
            )?,
            "true"
        );
        assert_eq!(eval(&mut realm, "new Uint8Array(words.buffer)[0]")?, "1");
        assert_eq!(
            eval(
                &mut realm,
                "let extra = new Uint8Array([9]); extra[0] === 9 && auto[0] === 3 && extra.buffer !== auto.buffer"
            )?,
            "true"
        );

        let mut fresh = Realm::with_config(super::test_config())?;
        eval(
            &mut fresh,
            "var keep = new Uint8Array(8); keep[0] = 7; for (var i = 0; i < 30; i++) { var dead = new Uint8Array(8); } dead = null;",
        )?;
        fresh.collect_major()?;
        assert_eq!(fresh.external_handle_count(), 1);
        assert_eq!(eval(&mut fresh, "keep[0]")?, "7");
        Ok(())
    }
    #[test]
    fn number_constants_and_negative_bigint_bitwise() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §21.1.2 (Number constructor constants).
        for source in [
            "Number.MAX_VALUE === 1.7976931348623157e308",
            "Number.MIN_VALUE === 5e-324",
            "Number.EPSILON === Math.pow(2, -52)",
            "Number.MAX_SAFE_INTEGER === 9007199254740991",
            "Number.MIN_SAFE_INTEGER === -9007199254740991",
            "Number.POSITIVE_INFINITY === Infinity",
            "Number.NEGATIVE_INFINITY === -Infinity",
            "Number.NaN !== Number.NaN",
            "Number.MAX_VALUE = 1; Number.MAX_VALUE === 1.7976931348623157e308",
            "Number() === 0",
            "Number(undefined) !== Number(undefined)",
            "Number(new Number(void 0)) !== Number(new Number(void 0))",
            "String() === ''",
            "String(undefined) === 'undefined'",
            "new Object('x').constructor === String",
            "new Object(1).constructor === Number",
            "new Object(true).constructor === Boolean",
            "Object(null).constructor === Object",
            "Number.isFinite(1) && !Number.isFinite('1') && !Number.isFinite(NaN)",
            "Number.isNaN(NaN) && !Number.isNaN('NaN')",
            "Number.isInteger(1) && !Number.isInteger(1.5) && !Number.isInteger('1')",
            "Number.isSafeInteger(9007199254740991) && !Number.isSafeInteger(9007199254740992)",
            "Number.parseInt('42px') === 42 && Number.parseFloat('1.5x') === 1.5",
            "(255).toString(16) === 'ff'",
            "(-255).toString(16) === '-ff'",
            "(0.5).toString(2) === '0.1'",
            "(123).toString() === '123'",
            "NaN.toString(2) === 'NaN'",
            "(1.005).toFixed(2) === '1.00'",
            "(1.25).toFixed(1) === '1.3'",
            "(0).toFixed(2) === '0.00'",
            "(1e21).toFixed(2) === '1e+21'",
            "typeof Symbol.species === 'symbol'",
            "Object.getOwnPropertyDescriptor(Symbol, 'species').writable === false",
            "typeof Symbol.hasInstance === 'symbol' && typeof Symbol.asyncIterator === 'symbol'",
            "typeof Symbol.match === 'symbol' && typeof Symbol.replace === 'symbol'",
            "Promise[Symbol.species] === Promise",
            "var ps=Object.getOwnPropertyDescriptor(Promise, Symbol.species); typeof ps.get === 'function' && ps.set === undefined && !ps.enumerable && ps.configurable",
            "Object.prototype.hasOwnProperty.call(isFinite, 'name') && isFinite.name === 'isFinite'",
            "var nf=Object.getOwnPropertyDescriptor(isFinite, 'name'); nf.value === 'isFinite' && !nf.writable && !nf.enumerable && nf.configurable",
            "ps.get.name === 'get [Symbol.species]'",
            "delete isFinite.name && !Object.prototype.hasOwnProperty.call(isFinite, 'name')",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        // Spec: ECMA-262 §6.1.6.2.22–24 (infinite two's-complement bitwise ops).
        assert_eq!(eval(&mut realm, "-1n & -2n")?, "-2");
        assert_eq!(eval(&mut realm, "0n | -1n")?, "-1");
        assert_eq!(eval(&mut realm, "0n ^ -1n")?, "-1");
        assert_eq!(eval(&mut realm, "-3n & 5n")?, "5");
        assert_eq!(eval(&mut realm, "-3n | 5n")?, "-3");
        assert_eq!(eval(&mut realm, "-3n ^ 5n")?, "-8");
        Ok(())
    }
    #[test]
    fn object_prototype_own_property_methods_follow_spec_ordering() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.1.3.2–4. Prototype methods are generic, convert
        // the property key before the receiver where specified, and never
        // confuse a Symbol with a NUL-prefixed string key.
        for source in [
            "var o={a:1}; Object.defineProperty(o,'b',{value:2,enumerable:false}); o.hasOwnProperty('a') && !o.hasOwnProperty('toString') && o.propertyIsEnumerable('a') && !o.propertyIsEnumerable('b') && !o.propertyIsEnumerable('missing')",
            "var parent={inherited:1}; var child=Object.create(parent); child.propertyIsEnumerable('inherited') === false && child.hasOwnProperty('inherited') === false",
            "var boundHas=Function.prototype.call.bind(Object.prototype.hasOwnProperty); var boundEnum=Function.prototype.call.bind(Object.prototype.propertyIsEnumerable); var target={x:1}; Object.defineProperty(target,'hidden',{value:2,enumerable:false}); boundHas(target,'x') && !boundHas(target,'toString') && boundEnum(target,'x') && !boundEnum(target,'hidden')",
            "var sym=Symbol('key'); var keyed={}; keyed[sym]=1; keyed.hasOwnProperty(sym) && keyed.propertyIsEnumerable(sym) && Object.getOwnPropertySymbols(keyed)[0] === sym",
            "var nul='\\u0000'+'1'; var keyedNul={}; keyedNul[nul]=2; keyedNul.hasOwnProperty(nul) && keyedNul.propertyIsEnumerable(nul)",
            "var nulKey='\\u0000'+'1'; var collision={}; collision[nulKey]='string'; collision[Symbol.iterator]='symbol'; collision[nulKey] === 'string' && collision[Symbol.iterator] === 'symbol' && Object.getOwnPropertyNames(collision).length === 1 && Object.getOwnPropertyNames(collision)[0] === nulKey && Object.getOwnPropertySymbols(collision).length === 1 && Object.getOwnPropertySymbols(collision)[0] === Symbol.iterator",
            "var str='ab'; Object.prototype.hasOwnProperty.call(str,'0') && Object.prototype.propertyIsEnumerable.call(str,'0') && !Object.prototype.propertyIsEnumerable.call(str,'2') && !Object.prototype.propertyIsEnumerable.call(str,'length')",
            "var ta=new Uint8Array([7]); ta.propertyIsEnumerable('0') && !ta.propertyIsEnumerable('1') && !ta.propertyIsEnumerable('-0') && !ta.propertyIsEnumerable('0.5') && !ta.propertyIsEnumerable('length')",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(
                &mut realm,
                "var key={toString:function(){throw new Error('key-first')}}; try { Object.prototype.hasOwnProperty.call(null,key) } catch(e) { e.message }"
            )?,
            "key-first"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var key={toString:function(){throw new Error('enum-key-first')}}; try { Object.prototype.propertyIsEnumerable.call(null,key) } catch(e) { e.message }"
            )?,
            "enum-key-first"
        );
        assert_throws(
            &mut realm,
            "Object.prototype.hasOwnProperty.call(null,'x')",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "Object.prototype.propertyIsEnumerable.call(undefined,'x')",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn object_prototype_prototype_chain_locale_and_legacy_accessors() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.1.3.3, §20.1.3.5, §20.1.3.8, and §20.1.3.9.
        for source in [
            "var p={}; var c=Object.create(p); Object.prototype.isPrototypeOf(c) && p.isPrototypeOf(c) && !c.isPrototypeOf(p) && !Object.prototype.isPrototypeOf(0)",
            "var custom={toString:function(){return 'custom-string'}}; Object.prototype.toLocaleString.call(custom) === 'custom-string'",
            "var holder={toString:function(){return 'bound-locale'}}; Function.prototype.call.bind(Object.prototype.toLocaleString)(holder) === 'bound-locale'",
            "var proto={}; var target={}; target.__proto__=proto; target.__proto__ === proto && Object.getPrototypeOf(target) === proto",
            "var protoDesc=Object.getOwnPropertyDescriptor(Object.prototype,'__proto__'); typeof protoDesc.get === 'function' && typeof protoDesc.set === 'function' && protoDesc.enumerable === false && protoDesc.configurable === true",
            "var legacy={}; legacy.__defineGetter__('a',function(){return 7}); legacy.__defineSetter__('b',function(v){this.c=v*2}); legacy.b=4; legacy.a === 7 && legacy.c === 8 && typeof legacy.__lookupGetter__('a') === 'function' && typeof legacy.__lookupSetter__('b') === 'function' && legacy.propertyIsEnumerable('a')",
            "var data={d:1}; data.__lookupGetter__('d') === undefined && data.__lookupSetter__('d') === undefined",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_eq!(
            eval(
                &mut realm,
                "try { Object.prototype.isPrototypeOf.call(null,0); 'threw' } catch(e) { 'threw' }"
            )?,
            "threw"
        );
        assert_throws(
            &mut realm,
            "Object.prototype.isPrototypeOf.call(null,{})",
            "TypeError",
        )?;
        assert_eq!(eval(&mut realm, "Object.prototype.__proto__")?, "null");
        assert_throws(
            &mut realm,
            "Object.getOwnPropertyDescriptor(Object.prototype,'__proto__').get.call(null)",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "Object.getOwnPropertyDescriptor(Object.prototype,'__proto__').set.call(null,{})",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var locked={}; Object.preventExtensions(locked); Object.getOwnPropertyDescriptor(Object.prototype,'__proto__').set.call(locked,{})",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var obj={}; obj.__defineGetter__('x',null)",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn object_own_descriptors_keys_and_symbol_wrappers() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.1.2.8, §20.1.2.10–11, §20.4.3, and §7.1.20.
        for source in [
            "var data={}; Object.defineProperty(data,'x',{value:3,writable:false,enumerable:false,configurable:false}); var d=Object.getOwnPropertyDescriptor(data,'x'); d.value === 3 && d.writable === false && d.enumerable === false && d.configurable === false && !('get' in d) && !('set' in d)",
            "var acc={}; Object.defineProperty(acc,'x',{get:function(){return 4},enumerable:true,configurable:true}); var ad=Object.getOwnPropertyDescriptor(acc,'x'); typeof ad.get === 'function' && ad.set === undefined && ad.enumerable === true && ad.configurable === true && !('value' in ad) && !('writable' in ad)",
            "var missing=Object.getOwnPropertyDescriptor({},'missing'); missing === undefined",
            "var order={}; order.z=1; order[2]=2; order[1]=3; order.a=4; Object.defineProperty(order,'hidden',{value:5,enumerable:false}); Object.getOwnPropertyNames(order).join(',') === '1,2,z,a,hidden' && Object.keys(order).join(',') === '1,2,z,a'",
            "Object.getOwnPropertyNames([1]).join(',') === '0,length' && Object.keys([1]).join(',') === '0' && Object.getOwnPropertyNames([]).join(',') === 'length' && Object.keys([]).length === 0",
            "var sym=Symbol('desc'); var obj={}; Object.defineProperty(obj,sym,{value:8,enumerable:false,configurable:true,writable:true}); Object.getOwnPropertyNames(obj).length === 0 && Object.getOwnPropertySymbols(obj)[0] === sym && Object.getOwnPropertyDescriptor(obj,sym).value === 8",
            "var sbox=Object('ab'); var slen=Object.getOwnPropertyDescriptor(sbox,'length'); 'ab'.length === 2 && String('abc').length === 3 && slen.value === 2 && slen.writable === false && slen.enumerable === false && slen.configurable === false && Object.getOwnPropertyNames(sbox).join(',') === '0,1,length' && Object.keys(sbox).join(',') === '0,1' && Object.prototype.hasOwnProperty.call('ab','length')",
            "delete 'ab'[0] === false && delete 'ab'.length === false",
            "var swrite=Object('ab'); swrite.length = 9; swrite.length === 2",
            "var prim=Symbol('x'); var box=Object(prim); Object.getPrototypeOf(box) === Symbol.prototype && box.valueOf() === prim && box.toString() === 'Symbol(x)' && box.description === 'x' && Symbol.prototype.isPrototypeOf(box)",
            "var prim2=Symbol('x'); Object.prototype.hasOwnProperty.call(prim2,'x') === false && Object.prototype.toString.call(prim2) === '[object Symbol]'",
            "String(Symbol('explicit')) === 'Symbol(explicit)'",
            "var keep={}; Object.defineProperty(keep,'x',{value:1,writable:true,enumerable:true,configurable:true}); Object.defineProperty(keep,'x',{value:2}); var kd=Object.getOwnPropertyDescriptor(keep,'x'); kd.value === 2 && kd.writable === true && kd.enumerable === true && kd.configurable === true",
            "var keepAcc={}; Object.defineProperty(keepAcc,'a',{get:function(){return 1},enumerable:true,configurable:true}); Object.defineProperty(keepAcc,'a',{enumerable:false}); var kad=Object.getOwnPropertyDescriptor(keepAcc,'a'); typeof kad.get === 'function' && kad.enumerable === false && kad.configurable === true",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_throws(
            &mut realm,
            "Object.getOwnPropertyDescriptor(null,'x')",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "Object.getOwnPropertyNames(undefined)",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "var sealed={}; Object.preventExtensions(sealed); Object.defineProperty(sealed,'x',{value:1})",
            "TypeError",
        )?;
        assert_throws(&mut realm, "Symbol.prototype.valueOf.call({})", "TypeError")?;
        Ok(())
    }

    #[test]
    fn object_prototype_intrinsics_survive_snapshot_restore() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var snapSym=Symbol('snap'); var snapObj={}; snapObj[snapSym]=1; Object.defineProperty(snapObj,'hidden',{value:2,enumerable:false});",
        )?;
        let saved = realm.snapshot()?;
        eval(&mut realm, "snapObj = null; snapSym = null;")?;
        realm.restore(&saved)?;
        for source in [
            "snapObj.hasOwnProperty(snapSym) && snapObj.propertyIsEnumerable(snapSym) && !snapObj.propertyIsEnumerable('hidden')",
            "typeof Object.prototype.isPrototypeOf === 'function' && typeof Object.prototype.propertyIsEnumerable === 'function' && typeof Object.prototype.toLocaleString === 'function'",
            "typeof Object.getOwnPropertyDescriptor === 'function' && typeof Object.getOwnPropertyNames === 'function' && typeof Object.getOwnPropertySymbols === 'function'",
            "Object.getPrototypeOf(Object(Symbol('after'))) === Symbol.prototype",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        Ok(())
    }

    #[test]
    fn switch_break_and_nested_loop_control_flow() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §14.11.2 (switch evaluation) and §14.8.2
        // (breakable-statement targets). A switch is breakable but is skipped
        // when resolving an unlabeled continue.
        for (source, expected) in [
            ("switch(2){case 1:1;case 2:2;break;default:3}", "2"),
            ("var x=0;switch(1){case 1:x=1;break;case 2:x=2}x", "1"),
            ("var x=0;switch(2){case 1:x=1;case 2:x=2;case 3:x=3}x", "3"),
            (
                "var n=0;for(var i=0;i<3;i++){switch(i){case 1:continue;}n++}n",
                "2",
            ),
            (
                "var n=0;outer:switch(1){case 1:n=1;break outer;case 2:n=2}n",
                "1",
            ),
            ("switch(1){case 1:{let z=2;break;}}", "undefined"),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn object_prototype_introspection_methods() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.1.3.3–5. Transferred and receiver-uncurried
        // methods must use the supplied receiver, as Test262 propertyHelper does.
        for source in [
            "Function.prototype.isPrototypeOf(Number)",
            "Object.prototype.isPrototypeOf({})",
            "Object.prototype.isPrototypeOf.call(Number, Function.prototype) === false",
            "Object.prototype.propertyIsEnumerable.call({x:1}, 'x')",
            "Object.prototype.propertyIsEnumerable.call(Object, 'prototype') === false",
            "Object.prototype.propertyIsEnumerable.call('ab', '0')",
            "Object.prototype.propertyIsEnumerable.call({}, 'missing') === false",
            "var o={x:1}; Object.defineProperty(o,'hidden',{value:2,enumerable:false}); Object.prototype.propertyIsEnumerable.call(o,'hidden') === false",
            "({}).toLocaleString() === Object.prototype.toString.call({})",
            "Object.getOwnPropertyNames(Number).indexOf('MIN_VALUE') >= 0",
            "Object.getOwnPropertyNames({x:1}).join(',') === 'x'",
            "var nd=Object.getOwnPropertyDescriptor(Number,'MIN_VALUE'); nd.value === 5e-324 && !nd.writable && !nd.enumerable && !nd.configurable",
            "var ad=Object.getOwnPropertyDescriptor([], 'length'); ad.value === 0 && ad.writable && !ad.enumerable && !ad.configurable",
            "var sd=Object.getOwnPropertyDescriptor('ab', '0'); sd.value === 'a' && !sd.writable && sd.enumerable && !sd.configurable",
            "Object.getOwnPropertyDescriptor({}, 'missing') === undefined",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        assert_throws(
            &mut realm,
            "Object.prototype.propertyIsEnumerable.call(undefined, 'x')",
            "TypeError",
        )?;
        assert_throws(
            &mut realm,
            "Object.prototype.isPrototypeOf.call(undefined, {})",
            "TypeError",
        )?;
        Ok(())
    }

    #[test]
    fn reflect_namespace_and_object_operations() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §28.1 and §28.1.1–14.
        for source in [
            "typeof Reflect === 'object' && Object.getPrototypeOf(Reflect) === Object.prototype",
            "Reflect[Symbol.toStringTag] === 'Reflect'",
            "Reflect.apply.length === 3 && Reflect.construct.length === 2 && Reflect.defineProperty.length === 3",
            "Reflect.deleteProperty.length === 2 && Reflect.get.length === 2 && Reflect.getOwnPropertyDescriptor.length === 2",
            "Reflect.getPrototypeOf.length === 1 && Reflect.has.length === 2 && Reflect.isExtensible.length === 1",
            "Reflect.ownKeys.length === 1 && Reflect.preventExtensions.length === 1 && Reflect.set.length === 3 && Reflect.setPrototypeOf.length === 2",
            "Reflect.apply(function(a,b,c){return [this.x,a,b,c].join('|')},{x:'t'},[1,,3]) === 't|1||3'",
            "function C(a){this.a=a}; var ci=Reflect.construct(C,[7]); ci instanceof C && ci.a === 7",
            "function C2(){}; function D(){}; D.prototype={mark:1}; var di=Reflect.construct(C2,[],D); Object.getPrototypeOf(di) === D.prototype",
            "var target={x:1}; Reflect.has(target,'x') && !Reflect.has(target,'missing')",
            "var protoObj={inherited:2}; var child=Object.create(protoObj); Reflect.getPrototypeOf(child) === protoObj && Reflect.has(child,'inherited')",
            "var pe={}; Reflect.isExtensible(pe) && Reflect.preventExtensions(pe) === true && !Reflect.isExtensible(pe)",
            "var del={x:1}; Reflect.deleteProperty(del,'x') === true && !('x' in del) && Reflect.deleteProperty(del,'missing') === true",
            "var po={}; Reflect.setPrototypeOf(po,Array.prototype) === true && Object.getPrototypeOf(po) === Array.prototype",
            "var cyclic={}; Reflect.setPrototypeOf(cyclic,cyclic) === false",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        for source in [
            "Reflect.get(1,'x')",
            "Reflect.set(1,'x',2)",
            "Reflect.ownKeys(null)",
            "Reflect.defineProperty({}, 'x', 1)",
            "Reflect.apply({}, null, [])",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        Ok(())
    }

    #[test]
    fn reflect_receiver_and_property_invariants() -> Result<(), VmError> {
        let mut realm = realm()?;
        for source in [
            "var receiver={name:'r'}; var holder={}; Object.defineProperty(holder,'x',{get:function(){return this.name}}); Reflect.get(holder,'x',receiver) === 'r'",
            "var sink={}; var sourceObj={}; Object.defineProperty(sourceObj,'x',{set:function(v){this.y=v},configurable:true}); var rx={}; Reflect.set(sourceObj,'x',4,rx) === true && rx.y === 4 && !('y' in sourceObj)",
            "var createdTarget={}; var createdReceiver={}; Object.setPrototypeOf(createdTarget,{}); Reflect.set(createdTarget,'fresh',9,createdReceiver) === true && createdReceiver.fresh === 9 && !('fresh' in createdTarget)",
            "var frozen={}; Object.defineProperty(frozen,'x',{value:1,writable:false,configurable:false}); Reflect.defineProperty(frozen,'x',{value:1}) === true",
            "var frozen2={}; Object.defineProperty(frozen2,'x',{value:1,writable:false,configurable:false}); Reflect.defineProperty(frozen2,'x',{value:2}) === false",
            "var nonext={}; Reflect.preventExtensions(nonext); Reflect.defineProperty(nonext,'x',{value:1}) === false",
            "var acc={}; Object.defineProperty(acc,'x',{get:function(){return 1},configurable:true}); Reflect.defineProperty(acc,'x',{value:2}) === true && acc.x === 2",
            "var arr=[1,2,3]; Reflect.defineProperty(arr,'length',{value:2}) === true && arr.length === 2 && arr[2] === undefined",
            "var desc=Reflect.getOwnPropertyDescriptor([], 'length'); desc.writable === true && desc.enumerable === false && desc.configurable === false",
            "var taInvalid=new Uint8Array(2); var converted=false; Reflect.set(taInvalid,'8',{valueOf:function(){converted=true; return 7}}) === true && converted && taInvalid[8] === undefined",
        ] {
            assert_eq!(eval(&mut realm, source)?, "true", "{source}");
        }
        eval(
            &mut realm,
            "var sym=Symbol('s'); var ordered={}; ordered.b=1; ordered[2]=2; ordered[1]=1; ordered[sym]=3; ordered.a=4;",
        )?;
        assert_eq!(
            eval(
                &mut realm,
                "var keys=Reflect.ownKeys(ordered); keys[0] === '1' && keys[1] === '2' && keys[2] === 'b' && keys[3] === 'a' && typeof keys[4] === 'symbol'"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn async_await_execution_order_and_completion() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var order = []; var seen; async function f(x) { order.push('start' + x); var y = await Promise.resolve(x + 1); order.push('resume' + y); return y + 1; } order.push('before'); var fp = f(1); order.push('after'); fp.then(function(v) { seen = v; order.push('then' + v); });",
        )?;
        assert_eq!(
            eval(&mut realm, "order.join(',')")?,
            "before,start1,after,resume2,then3"
        );
        assert_eq!(eval(&mut realm, "seen")?, "3");
        assert_eq!(eval(&mut realm, "fp instanceof Promise")?, "true");
        eval(
            &mut realm,
            "var AF = f.constructor; var AsyncFunctionPrototype = Object.getPrototypeOf(f);",
        )?;
        assert_eq!(eval(&mut realm, "typeof AsyncFunctionPrototype")?, "object");
        assert_eq!(
            eval(&mut realm, "Object.getPrototypeOf(AF) === Function")?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "Object.getPrototypeOf(AF.prototype) === Function.prototype"
            )?,
            "true"
        );
        assert_eq!(eval(&mut realm, "f instanceof Function")?, "true");
        assert_eq!(eval(&mut realm, "AF.name")?, "AsyncFunction");
        assert_eq!(eval(&mut realm, "AF.length")?, "1");
        assert_eq!(
            eval(&mut realm, "AsyncFunctionPrototype[Symbol.toStringTag]")?,
            "AsyncFunction"
        );
        assert_eq!(eval(&mut realm, "f.hasOwnProperty('prototype')")?, "false");
        assert_eq!(
            eval(&mut realm, "typeof globalThis.AsyncFunction")?,
            "undefined"
        );
        Ok(())
    }

    #[test]
    fn async_await_control_flow_rejection_and_arguments() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var log=[]; function push(x){ log.push(x); return x; } async function f(x) { try { var y = push('a' + (await Promise.resolve(1))); push('b' + y); if (x) { throw 'thrown'; } return await Promise.reject('reject' + y); } catch (e) { push('catch' + e); return 'caught'; } finally { push('finally'); } } f(0).then(function(v){push('value'+v)}, function(e){push('error'+e)});",
        )?;
        assert_eq!(
            eval(&mut realm, "log.join('|')")?,
            "a1|ba1|catchrejecta1|finally|valuecaught"
        );
        eval(&mut realm, "log=[]; 0")?;
        eval(
            &mut realm,
            "async function argtest(x) { return (function(){})(), [await Promise.resolve(x), await Promise.resolve(x+1)].join('-'); } argtest(2).then(function(v){log.push(v)});",
        )?;
        assert_eq!(eval(&mut realm, "log.join('|')")?, "2-3");
        eval(
            &mut realm,
            "log=[]; async function sumlater() { return push('pre') + (await Promise.resolve(2)) + push('post'); } sumlater().then(function(v){log.push('sum'+v)});",
        )?;
        assert!(eval(&mut realm, "log.join('|')")?.contains("sum"));
        Ok(())
    }

    #[test]
    fn async_functions_no_await_throw_thenable_and_this() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var log=[]; async function plain(){ log.push('body'); return 7; } log.push('pre'); var pp=plain(); log.push('post'); pp.then(function(v){log.push('then'+v)});",
        )?;
        assert_eq!(eval(&mut realm, "log.join(',')")?, "pre,body,post,then7");
        eval(
            &mut realm,
            "log=[]; async function bad(){ throw 'boom'; } bad().then(0, function(e){log.push('err'+e)}); async function thenable(){ return { then: function(res){ res('adopted'); } }; } thenable().then(function(v){log.push('val'+v)});",
        )?;
        assert_eq!(eval(&mut realm, "log.join(',')")?, "errboom,valadopted");
        eval(
            &mut realm,
            "log=[]; var obj={x:4, async m(){ return this.x + await Promise.resolve(1); }}; obj.m().then(function(v){log.push(v)}); var outer={x:9, f: async () => this.x, t:this};",
        )?;
        assert_eq!(eval(&mut realm, "log.join(',')")?, "5");
        assert_throws(&mut realm, "new (async function(){})()", "TypeError")?;
        Ok(())
    }

    #[test]
    fn async_await_suspend_inside_calls_loops_and_finally() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var out=[]; function join3(a,b,c){ return a + ',' + b + ',' + c; } async function f(){ var r = join3('pre', await Promise.resolve('mid'), 'post'); out.push(r); for (var i = 0; i < 2; i++) { var x = await Promise.resolve(i); out.push('loop' + x + ':' + i); } try { return await Promise.resolve('body'); } finally { out.push('finally'); } } f().then(function(v){out.push('ret'+v)});",
        )?;
        assert_eq!(
            eval(&mut realm, "out.join('|')")?,
            "pre,mid,post|loop0:0|loop1:1|finally|retbody"
        );
        eval(
            &mut realm,
            "out=[]; async function g(){ try { await Promise.reject('no'); return 'unreached'; } finally { out.push('gfinally'); } } g().then(0, function(e){out.push('gerr'+e)});",
        )?;
        assert_eq!(eval(&mut realm, "out.join('|')")?, "gfinally|gerrno");
        Ok(())
    }

    #[test]
    fn dynamic_function_constructors_use_global_scope_and_correct_prototypes() -> Result<(), VmError>
    {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.2.1.1 and §20.2.1.1.1. Dynamic functions are
        // anonymous, inherit no caller locals, and `%Function%` instances are constructors.
        assert_eq!(eval(&mut realm, "Function('return 40 + 2')()")?, "42");
        assert_eq!(
            eval(
                &mut realm,
                "var dynamicProbe = 8; function outer(){ var dynamicProbe = 1; return Function('return dynamicProbe')(); } outer()"
            )?,
            "8"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var df = Function('a', 'b', 'return a + b'); df.length + ':' + df.name + ':' + df(2, 3)"
            )?,
            "2:anonymous:5"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var DFInstance = new (Function('return function(){}'))(); var Made = Function('this.x = 4'); var obj = new Made(); obj.x"
            )?,
            "4"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var customProto = {mark: 9}; var nt = function(){}; nt.prototype = customProto; Object.getPrototypeOf(Reflect.construct(Function, ['return 1'], nt)) === customProto"
            )?,
            "true"
        );
        assert_throws(
            &mut realm,
            "Function('a){return 1}', 'return 2')",
            "SyntaxError",
        )?;
        assert_throws(
            &mut realm,
            "Function('a=0', '\"use strict\"; return 1')",
            "SyntaxError",
        )?;
        Ok(())
    }

    #[test]
    fn function_to_string_reports_source_text_and_native_form() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.2.3.5 — a user-defined function returns the exact
        // source text of its production, while built-ins and bound functions
        // (no `[[SourceText]]`) return a string with NativeFunction syntax. A
        // class constructor reports the class production, not `constructor`.
        let value = eval(
            &mut realm,
            "var out = [];\n\
             function decl(a) { return a; }\n\
             var expr = function /*c*/ named() { return 1; };\n\
             var arrow = (x) => x * 2;\n\
             var obj = { /*b*/ m ( ) { } };\n\
             class C { constructor() {} static s() {} }\n\
             out.push(decl.toString(), expr.toString(), arrow.toString(), obj.m.toString(), C.toString(), C.s.toString());\n\
             out.push(Array.prototype.map.toString().indexOf('[native code]') >= 0);\n\
             out.push(decl.bind(null).toString().indexOf('[native code]') >= 0);\n\
             out.join('|')",
        )?;
        assert_eq!(
            value,
            "function decl(a) { return a; }|\
             function /*c*/ named() { return 1; }|\
             (x) => x * 2|\
             m ( ) { }|\
             class C { constructor() {} static s() {} }|\
             s() {}|true|true"
        );
        Ok(())
    }

    #[test]
    fn function_source_text_survives_eval_collection_and_snapshot() -> Result<(), VmError> {
        let mut realm = realm()?;
        // `[[SourceText]]` belongs to the function, not to the program that
        // happened to be running when it was created (ECMA-262 §20.2.3.5).
        eval(
            &mut realm,
            "function outer() { return function inner(a) { return a; }; }
             var kept = [outer(), outer(), (0, eval)('(function fromEval() { return 7; })')];
             var shape = () => kept.map(String).join('|') + '|' + outer;",
        )?;
        let expected = "function inner(a) { return a; }|function inner(a) { return a; }|\
                        function fromEval() { return 7; }|\
                        function outer() { return function inner(a) { return a; }; }";
        assert_eq!(eval(&mut realm, "shape()")?, expected);
        realm.collect_minor()?;
        realm.collect_minor()?;
        assert_eq!(eval(&mut realm, "shape()")?, expected);
        let saved = realm.snapshot()?;
        eval(&mut realm, "kept = []; outer = null")?;
        realm.restore(&saved)?;
        assert_eq!(eval(&mut realm, "shape()")?, expected);
        Ok(())
    }

    #[test]
    fn own_keys_keep_their_order_and_shadowing_at_any_size() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ECMA-262 §10.1.11.1: integer keys ascend, then strings in creation
        // order. §14.7.5.10: `for-in` visits each name once, and a
        // non-enumerable own name hides an enumerable inherited one. The sizes
        // sit on both sides of the switch from scanning to hashing.
        for size in [3, 15, 16, 17, 400] {
            let source = format!(
                "(function () {{
                   var proto = {{}}, own = Object.create(proto), want = [], i;
                   for (i = 0; i < {size}; i++) {{ own['name' + i] = i; want.push('name' + i); }}
                   for (i = {size}; i-- > 0;) own[i] = i;
                   for (i = 0; i < {size}; i++) proto['name' + i] = -1;
                   proto.inheritedNameLongerThanTheInlineBuffer = 1;
                   Object.defineProperty(own, 'hidden', {{ value: 1 }});
                   proto.hidden = 2;
                   var indexes = want.map(function (_, at) {{ return String(at); }});
                   var expected = indexes.concat(want);
                   var seen = [];
                   for (var key in own) seen.push(key);
                   return [
                     Object.keys(own).join() === expected.join(),
                     Object.getOwnPropertyNames(own).join() === expected.concat('hidden').join(),
                     seen.join() ===
                       expected.concat('inheritedNameLongerThanTheInlineBuffer').join(),
                   ].join();
                 }})()"
            );
            assert_eq!(eval(&mut realm, &source)?, "true,true,true", "{size}");
        }
        Ok(())
    }

    #[test]
    fn string_code_units_agree_for_short_long_and_non_ascii_text() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ECMA-262 §22.1.3 works on UTF-16 code units whatever the storage.
        // 64 and 65 sit on both sides of the stack-widening limit.
        for (source, expected) in [
            ("''.length + ':' + ''.charCodeAt(0)", "0:NaN"),
            ("'abc'.charCodeAt(1) + ':' + 'abc'.length", "98:3"),
            (
                "'x'.repeat(64).lastIndexOf('x') + ':' + 'x'.repeat(65).lastIndexOf('x')",
                "63:64",
            ),
            (
                "'a\u{1F600}b'.length + ':' + 'a\u{1F600}b'.charCodeAt(2)",
                "4:56832",
            ),
            (
                "'\\uD83Dq'.charCodeAt(0) + ':' + '\\uD83Dq'.length",
                "55357:2",
            ),
            // The same receiver asked twice, so a cached answer is covered too.
            (
                "(function (s) { return s.charCodeAt(0) + s.charCodeAt(69); })('a'.repeat(70))",
                "194",
            ),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn string_values_name_properties_like_their_literals() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ECMA-262 §7.1.19. A string primitive is used as is, a String object
        // goes through `toString`, and canonical indexes share one key.
        for (source, expected) in [
            ("var k = 'b' + 'c', o = {}; o[k] = 1; o.bc", "1"),
            (
                "var k = '1' + '0', a = []; a[k] = 7; a.length + ':' + a[10]",
                "11:7",
            ),
            (
                "var o = {}; o['0' + '1'] = 1; o[1] = 2; Object.keys(o).join()",
                "1,01",
            ),
            (
                "var w = new String('raw'); w.toString = function () { return 'own'; };
                 var o = {}; o[w] = 1; Object.keys(o).join()",
                "own",
            ),
            (
                "var w = Object.preventExtensions(new String('raw'));
                 w.valueOf = 0; var o = {}; o[w] = 1; Object.keys(o).join()",
                "raw",
            ),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        Ok(())
    }

    /// Each case runs at sizes and shapes on both sides of the plain access
    /// paths, so a disagreement with the general algorithms shows as a wrong
    /// answer here.
    fn assert_cases(cases: &[(&str, &str)]) -> Result<(), VmError> {
        for (source, expected) in cases {
            let mut realm = realm()?;
            assert_eq!(eval(&mut realm, source)?, *expected, "{source}");
        }
        Ok(())
    }

    #[test]
    fn property_reads_honour_accessors_holes_and_exotic_objects() -> Result<(), VmError> {
        // ECMA-262 §10.1.8 (`OrdinaryGet`).
        assert_cases(&[
            (
                "var p = { get who() { return this.tag; } }, o = Object.create(p);
                 o.tag = 'own'; p.tag = 'proto'; o.who + ':' + p.who",
                "own:proto",
            ),
            (
                "var o = Object.defineProperty({}, 'x', { set: function () {} }); String(o.x)",
                "undefined",
            ),
            (
                "function f() {} var before = f.name; delete f.name;
                 before + ':' + f.name + ':' + (function () {}).name + ':' + (() => 1).length",
                "f:::0",
            ),
            (
                "class A { static get name() { return 'own'; } } A.name",
                "own",
            ),
            (
                "'use strict'; function f() {}
                 try { String(f.caller) } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            (
                "var a = [1, , 3]; Array.prototype[1] = 'inherited';
                 var out = a[1] + ':' + a[9] + ':' + a.length; delete Array.prototype[1]; out",
                "inherited:undefined:3",
            ),
            (
                "var a = [1, 2]; Object.defineProperty(a, 0, { get: function () { return this.length; } });
                 a[0] + ':' + a['1'] + ':' + a['01']",
                "2:2:undefined",
            ),
            (
                "var o = Object.create(new Proxy({}, { get: function (t, k) { return 'trap ' + String(k); } }));
                 o.own = 1; o.own + ':' + o.missing + ':' + o[3]",
                "1:trap missing:trap 3",
            ),
            (
                "var o = Object.create(new Uint8Array([5, 6])); String(o[1]) + ':' + String(o[2])",
                "6:undefined",
            ),
            (
                "var o = Object.create(new String('ab')); o[0] + o[1] + o.length + String(o[2])",
                "ab2undefined",
            ),
            (
                "(function (a) { arguments[0] = 'linked'; return a + ':' + arguments[0]; })('first')",
                "linked:linked",
            ),
            (
                "Object.defineProperty(Number.prototype, 'me', { get: function () { 'use strict'; return typeof this; } });
                 (5).me",
                "number",
            ),
            (
                "Object.defineProperty(String.prototype, 'me', { get: function () { 'use strict'; return typeof this; } });
                 'x'.me + ':' + ('x').missing + ':' + ('x').constructor.name",
                "string:undefined:String",
            ),
            (
                "var o = {}; o['4294967295'] = 'not an index'; o['4294967294'] = 'index'; o['007'] = 'text';
                 o[4294967295] + ':' + o[4294967294] + ':' + o[7] + ':' + Object.keys(o).join()",
                "not an index:index:undefined:4294967294,4294967295,007",
            ),
            (
                "var o = {}, chain = o; for (var i = 0; i < 200; i++) chain = Object.create(chain);
                 o.deep = 'found'; chain.deep + ':' + chain.missing",
                "found:undefined",
            ),
        ])
    }

    #[test]
    fn property_writes_honour_the_whole_prototype_chain() -> Result<(), VmError> {
        // ECMA-262 §10.1.9 (`OrdinarySet`), §10.4.2.1 (array `[[DefineOwnProperty]]`).
        assert_cases(&[
            (
                "var log = '', p = { set x(v) { log += v + ':' + (this === o); } }, o = Object.create(p);
                 o.x = 1; log + ':' + o.hasOwnProperty('x')",
                "1:true:false",
            ),
            (
                "'use strict'; var p = Object.defineProperty({}, 'x', { value: 1 }), o = Object.create(p);
                 try { o.x = 2; 'written' } catch (e) { e.constructor.name + o.x }",
                "TypeError1",
            ),
            (
                "'use strict'; var o = Object.freeze({ x: 1 }), out = '';
                 ['x', 'y'].forEach(function (k) { try { o[k] = 2; } catch (e) { out += e.constructor.name; } });
                 out + Object.keys(o).join() + o.x",
                "TypeErrorTypeErrorx1",
            ),
            (
                "var o = Object.preventExtensions({ x: 1 }); o.x = 2; o.y = 3; o.x + ':' + o.y",
                "2:undefined",
            ),
            (
                "var o = Object.defineProperty({}, 'x', { value: 1, writable: true }); o.x = 2;
                 JSON.stringify(Object.getOwnPropertyDescriptor(o, 'x'))",
                "{\"value\":2,\"writable\":true,\"enumerable\":false,\"configurable\":false}",
            ),
            (
                "var o = Object.create({ x: 1 }); o.x = 2;
                 JSON.stringify(Object.getOwnPropertyDescriptor(o, 'x'))",
                "{\"value\":2,\"writable\":true,\"enumerable\":true,\"configurable\":true}",
            ),
            (
                "var log = '', o = Object.create(new Proxy({}, { set: function (t, k, v) { log += k + v; return true; } }));
                 o.x = 1; o[2] = 3; log + ':' + Object.keys(o).length",
                "x123:0",
            ),
            (
                "function f() {} f.name = 'changed'; f.other = 1; f.name + ':' + f.other",
                "f:1",
            ),
            (
                "'use strict'; var a = Object.defineProperty([1], 'length', { writable: false }), out = '';
                 a[0] = 2; try { a[1] = 3; } catch (e) { out = e.constructor.name; }
                 out + ':' + a.length + ':' + a[0]",
                "TypeError:1:2",
            ),
            (
                "var a = []; a[3] = 'x'; a['5'] = 'y'; a[4294967295] = 'z';
                 a.length + ':' + Object.keys(a).join()",
                "6:3,5,4294967295",
            ),
            (
                "var a = [1, 2, 3]; a.length = 1; a[1] = 'new'; a.join() + ':' + a.length",
                "1,new:2",
            ),
            (
                "var hit = ''; Object.defineProperty(Array.prototype, 2, { set: function (v) { hit += v; }, configurable: true });
                 var a = []; a[2] = 'seen'; var made = [1, 2, 3]; delete Array.prototype[2];
                 hit + ':' + a.length + ':' + made[2]",
                "seen:0:3",
            ),
            (
                "var hit = 0; Object.defineProperty(Object.prototype, 'q', { set: function () { hit++; }, configurable: true });
                 var literal = { q: 1 }; var parsed = JSON.parse('{\"q\":2}'); var o = {}; o.q = 3;
                 delete Object.prototype.q; hit + ':' + literal.q + ':' + parsed.q + ':' + o.q",
                "1:1:2:undefined",
            ),
            (
                "(function (a) { arguments[0] = 'linked'; arguments.extra = 1; return a + arguments.extra; })('x')",
                "linked1",
            ),
        ])
    }

    #[test]
    fn identifier_reads_honour_every_kind_of_scope() -> Result<(), VmError> {
        // ECMA-262 §9.1.2.1 (`GetIdentifierReference`) and §9.1.1 (environment records).
        assert_cases(&[
            (
                "var x = 'global'; with ({ x: 'with' }) { (function () { return x; })() }",
                "with",
            ),
            (
                "var x = 'global', o = { x: 'hidden' }; o[Symbol.unscopables] = { x: true };
                 with (o) { x }",
                "global",
            ),
            (
                "try { (function () { late; let late = 1; })() } catch (e) { e.constructor.name }",
                "ReferenceError",
            ),
            (
                "try { nowhere } catch (e) { e.constructor.name + typeof nowhere }",
                "ReferenceErrorundefined",
            ),
            (
                "var n = 0; Object.defineProperty(globalThis, 'counted', { get: function () { return ++n; } });
                 counted + ':' + counted",
                "1:2",
            ),
            (
                "Object.prototype.inherited = 'yes'; var out = inherited; delete Object.prototype.inherited; out",
                "yes",
            ),
            (
                "var fns = []; for (let i = 0; i < 3; i++) fns.push(function () { return i; });
                 fns.map(function (f) { return f(); }).join()",
                "0,1,2",
            ),
            (
                "(function (a, b = a) { var a = 2; return a + ':' + b; })(1)",
                "2:1",
            ),
            (
                "with ({ f: function () { return this.tag; }, tag: 'receiver' }) { f() }",
                "receiver",
            ),
            (
                "var f = 5; try { f() } catch (e) { e.constructor.name }",
                "TypeError",
            ),
        ])
    }

    #[test]
    fn strings_index_join_and_order_by_code_unit() -> Result<(), VmError> {
        // ECMA-262 §10.4.3.5 (`StringGetOwnProperty`), §13.15.3 (`+`), and
        // §7.2.12 (`IsLessThan`), over ASCII, astral, and unpaired units.
        assert_cases(&[
            (
                "var s = 'a'.repeat(70) + 'z'; s[70] + s[0] + s[71] + s.length + s['70'] + s['070']",
                "zaundefined71zundefined",
            ),
            (
                "var s = 'é\\u{1F600}'; [s[0], s[1].charCodeAt(0), s[2].charCodeAt(0), s[3], s.length].join()",
                "é,55357,56832,,3",
            ),
            (
                "var s = '\\uD83Dq'; s[0].charCodeAt(0) + ':' + s[1] + ':' + (0 in Object(s)) + ':' + (2 in Object(s))",
                "55357:q:true:false",
            ),
            (
                "var hi = '\\uD83D', lo = '\\uDE00', s = hi + lo; s === '\\u{1F600}' && s.length === 2",
                "true",
            ),
            (
                "var s = '\\uD83D' + 1 + null; s.length + ':' + s.charCodeAt(0)",
                "6:55357",
            ),
            (
                "1 + '2' + 3 + true + undefined + null + -0 + 0.5 + 1e21",
                "123trueundefinednull00.51e+21",
            ),
            ("1 + 2 + '3'", "33"),
            (
                "try { 'a' + Symbol('b') } catch (e) { e.constructor.name }",
                "TypeError",
            ),
            ("'n' + 10n + 5n", "n105"),
            (
                "'a' + { valueOf: function () { return 1; } } + { toString: function () { return 'b'; } } + [1, 2]",
                "a1b1,2",
            ),
            (
                "['a' < 'b', 'b' < 'a', 'a' < 'a', 'a' < 'ab', 'ab' < 'a', '' < 'a', 'Z' < 'a', '10' < '9'].join()",
                "true,false,false,true,false,true,true,true",
            ),
            (
                "['\\u{1F600}' < '\\uFF5E', '\\uFF5E' < '\\u{1F600}', 'é' < 'z', '\\uD83D' < '\\u{1F600}'].join()",
                "true,false,false,true",
            ),
            (
                "['a' <= 'a', 'a' >= 'b', 'b' > 'a', '2' < 10, 'x' < 1, 'x' >= 1].join()",
                "true,false,true,true,false,false",
            ),
        ])
    }

    #[test]
    fn loose_equality_with_null_converts_nothing() -> Result<(), VmError> {
        // ECMA-262 §7.2.13 (`IsLooselyEqual`) steps 2 and 3, and Annex B §B.3.6.2.
        assert_cases(&[
            (
                "var asked = 0, o = { valueOf: function () { asked++; return null; } };
                 [o == null, null == o, undefined == o, asked].join()",
                "false,false,false,0",
            ),
            (
                "[null == undefined, undefined == null, null == null, null == 0, 0 == null, '' == null, null == false].join()",
                "true,true,true,false,false,false,false",
            ),
        ])?;
        let mut realm = realm()?;
        realm.install_test262_host()?;
        assert_eq!(
            eval(
                &mut realm,
                "var d = $262.IsHTMLDDA; [d == null, undefined == d, d === null, d == 0, d != null].join()"
            )?,
            "true,true,false,false,false"
        );
        Ok(())
    }

    #[test]
    fn arguments_object_is_observable_from_every_form_that_can_reach_it() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ECMA-262 §10.2.11 steps 15 to 22. The object is only skipped when
        // neither the function nor the arrows and direct evals inside it can
        // name it, so each of these must still see its own call's arguments.
        for (source, expected) in [
            ("(function () { return arguments.length; })(1, 2)", "2"),
            ("(function () { return (() => arguments[0])(); })(5)", "5"),
            (
                "(function () { return (() => () => arguments[1])()(); })(5, 6)",
                "6",
            ),
            (
                "(function () { return eval('arguments.length'); })(1, 2, 3)",
                "3",
            ),
            (
                "(function () { return (() => eval('arguments[0]'))(); })(8)",
                "8",
            ),
            ("(function (a, b = arguments[0]) { return b; })(4)", "4"),
            (
                "(function (a = eval('arguments.length')) { return a; })()",
                "0",
            ),
            (
                "(function () { return `${arguments.length}`; })(1, 1, 1, 1)",
                "4",
            ),
            ("(function () { return \\u0061rguments.length; })(1)", "1"),
            (
                "(function () { return { arguments }.arguments.length; })(1)",
                "1",
            ),
            (
                "(function () { class K { [arguments[0]]() { return 'm'; } } return new K().k(); })('k')",
                "m",
            ),
            (
                "(function () { return (function () { return arguments.length; })(1) + arguments.length; })(1, 2)",
                "3",
            ),
            ("(function (a) { arguments[0] = 9; return a; })(1)", "9"),
            (
                "(function (a) { 'use strict'; arguments[0] = 9; return a; })(1)",
                "1",
            ),
            ("(function () { return typeof arguments; })()", "object"),
            ("(function (arguments) { return arguments; })(3)", "3"),
            (
                "(function () { var arguments; return arguments.length; })(1)",
                "1",
            ),
            (
                "(function () { with ({ x: 1 }) { return arguments.length + x; } })(1)",
                "2",
            ),
            (
                "({ get v() { return arguments.length; } }).v + ({ m() { return arguments[0]; } }).m('z')",
                "0z",
            ),
            (
                "[...(function* () { yield arguments.length; yield* arguments; })(1, 2)].join()",
                "2,1,2",
            ),
            (
                "Function('return arguments.length')(1, 2) + new Function('a = arguments.length', 'return a')()",
                "2",
            ),
        ] {
            assert_eq!(eval(&mut realm, source)?, expected, "{source}");
        }
        assert_throws(&mut realm, "(() => arguments)()", "ReferenceError")?;
        Ok(())
    }

    #[test]
    fn dynamic_async_function_constructor_and_eval_environment_after_await() -> Result<(), VmError>
    {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var AsyncFunction = (async function(){}).constructor; var af = AsyncFunction('a', 'return await Promise.resolve(a + 1)'); var seen; af(2).then(function(v){ seen = v; });",
        )?;
        // Spec: ECMA-262 §25.7.1.1 and §20.2.1.1.1. `%AsyncFunction%` works both
        // as a call and as a constructor, while created async instances do not.
        assert_eq!(eval(&mut realm, "seen")?, "3");
        assert_eq!(
            eval(
                &mut realm,
                "af.length + ':' + af.name + ':' + (af instanceof Promise)"
            )?,
            "1:anonymous:false"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var af2 = new AsyncFunction('a,b', 'return await Promise.resolve(a + b)'); af2.length"
            )?,
            "2"
        );
        assert_throws(&mut realm, "new af()", "TypeError")?;
        eval(
            &mut realm,
            "var evalScopeResult; async function evalScope(){ await Promise.resolve(); eval('var dynamicEvalLocal = 6'); return typeof dynamicEvalLocal + ':' + String(globalThis.dynamicEvalLocal); } evalScope().then(function(v){ evalScopeResult = v; });",
        )?;
        assert_eq!(eval(&mut realm, "evalScopeResult")?, "number:undefined");
        Ok(())
    }

    #[test]
    fn async_continuation_survives_snapshot_and_gc_across_evals() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var resolveLater; var log=[]; async function f(){ var prefix='kept'; var x = await new Promise(function(resolve){ resolveLater = resolve; }); log.push(prefix + x); return x + 1; } var result = f(); result.then(function(v){ log.push('then' + v); });",
        )?;
        let saved = realm.snapshot()?;
        eval(
            &mut realm,
            "for (var i = 0; i < 40; i++) { var garbage = { index: i, values: [i, i + 1] }; } garbage = null;",
        )?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        eval(&mut realm, "resolveLater(8);")?;
        assert_eq!(eval(&mut realm, "log.join(',')")?, "kept8,then9");
        realm.collect_major()?;
        assert_eq!(
            eval(
                &mut realm,
                "result instanceof Promise && log.join(',') === 'kept8,then9'"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn promise_jobs_keep_spec_records_live_across_in_callback_minor_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A reaction job is popped before its handler runs. Its capability,
        // thenable resolving functions, and completion still have to survive a
        // moving nursery safepoint inside the script callback (ECMA-262
        // §27.2.2.1–2 and SPEC.md §9 precise rooting).
        eval(
            &mut realm,
            "var gcOut = []; var gcBase = Promise.resolve(1); gcBase.then(function(v) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 'x' + i, values: [i, i + 1] }; } return v + 1; }).then(function(v) { gcOut.push('reaction' + v); });",
        )?;
        eval(
            &mut realm,
            "var gcConstructed = new Promise(function(resolve) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 'c' + i, values: [i, i + 1] }; } resolve(3); }); gcConstructed.then(function(v) { gcOut.push('ctor' + v); });",
        )?;
        eval(
            &mut realm,
            "Promise.resolve({ then: function(resolve) { for (var i = 0; i < 500; i++) { var garbage = { index: i, text: 't' + i, values: [i, i + 1] }; } resolve(4); } }).then(function(v) { gcOut.push('thenable' + v); });",
        )?;
        assert_eq!(
            eval(&mut realm, "gcOut.join(',')")?,
            "reaction2,ctor3,thenable4"
        );
        Ok(())
    }

    #[test]
    fn promise_constructor_then_catch_and_fifo_microtasks() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.3.1, §27.2.5.1, §27.2.5.4, and §27.2.2.1.
        assert_eq!(
            eval(
                &mut realm,
                "typeof Promise === 'function' && typeof Promise.resolve === 'function' && typeof Promise.reject === 'function' && typeof Promise.prototype.then === 'function' && typeof Promise.prototype.catch === 'function' && Promise.length === 1 && Promise.resolve.length === 1 && Promise.prototype.constructor === Promise",
            )?,
            "true"
        );
        eval(
            &mut realm,
            "var before = -1; var out = []; var p = new Promise(function(resolve, reject) { out.push('executor'); resolve(3); out.push('after'); }); var chained = p.then(function(v) { out.push('first:' + v); return v + 1; }); before = out.length;",
        )?;
        assert_eq!(eval(&mut realm, "before")?, "2");
        assert_eq!(eval(&mut realm, "out.join(',')")?, "executor,after,first:3");
        assert_eq!(
            eval(
                &mut realm,
                "chained instanceof Promise && chained !== p && Object.getPrototypeOf(p) === Promise.prototype"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "class SubPromise extends Promise {} var sub = new SubPromise(function(resolve) { resolve(1); }); sub instanceof SubPromise && sub instanceof Promise",
            )?,
            "true"
        );
        eval(
            &mut realm,
            "var subStatic = SubPromise.resolve(2); var subChain = sub.then(function(v) { return v; });",
        )?;
        assert_eq!(
            eval(
                &mut realm,
                "subStatic instanceof SubPromise && subChain instanceof Promise && subChain instanceof SubPromise",
            )?,
            "true"
        );

        eval(
            &mut realm,
            "var fifo = []; var base = Promise.resolve(1); base.then(function(v) { fifo.push('a' + v); return v + 1; }).then(function(v) { fifo.push('b' + v); }); base.then(function(v) { fifo.push('c' + v); });",
        )?;
        assert_eq!(eval(&mut realm, "fifo.join(',')")?, "a1,c1,b2");

        eval(
            &mut realm,
            "var caught = ''; Promise.reject(5).then(function(v) { caught = 'bad'; return v; }).catch(function(reason) { return reason + 1; }).then(function(v) { caught = String(v); });",
        )?;
        assert_eq!(eval(&mut realm, "caught")?, "6");

        eval(
            &mut realm,
            "var thrown = false; Promise.resolve(1).then(function() { throw new TypeError('callback'); }).catch(function(error) { thrown = error instanceof TypeError && error.message === 'callback'; });",
        )?;
        assert_eq!(eval(&mut realm, "thrown")?, "true");
        Ok(())
    }

    #[test]
    fn promise_resolution_rejection_edges_and_thenables() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.1.3, §27.2.1.3.1–2, §27.2.4.6–7, and §27.2.2.2.
        eval(
            &mut realm,
            "var first = 0; new Promise(function(resolve, reject) { resolve(1); reject(2); resolve(3); }).then(function(v) { first = v; });",
        )?;
        assert_eq!(eval(&mut realm, "first")?, "1");

        eval(
            &mut realm,
            "var executorReject = ''; new Promise(function(resolve, reject) { throw 'boom'; }).catch(function(reason) { executorReject = reason; });",
        )?;
        assert_eq!(eval(&mut realm, "executorReject")?, "boom");

        eval(
            &mut realm,
            "var resolveSelf; var selfPromise = new Promise(function(resolve) { resolveSelf = resolve; }); resolveSelf(selfPromise); var selfRejected = false; selfPromise.catch(function(error) { selfRejected = error instanceof TypeError; });",
        )?;
        assert_eq!(eval(&mut realm, "selfRejected")?, "true");

        eval(
            &mut realm,
            "var thenableValue = 0; var thenable = { then: function(resolve, reject) { resolve(7); } }; Promise.resolve(thenable).then(function(v) { thenableValue = v; });",
        )?;
        assert_eq!(eval(&mut realm, "thenableValue")?, "7");

        eval(
            &mut realm,
            "var nestedValue = 0; var inner = { then: function(resolve) { resolve(8); } }; var outer = { then: function(resolve) { resolve(inner); } }; Promise.resolve(outer).then(function(v) { nestedValue = v; });",
        )?;
        assert_eq!(eval(&mut realm, "nestedValue")?, "8");

        eval(
            &mut realm,
            "var getterRejected = false; var evil = {}; Object.defineProperty(evil, 'then', { get: function() { throw 'getter'; } }); Promise.resolve(evil).catch(function(reason) { getterRejected = reason === 'getter'; });",
        )?;
        assert_eq!(eval(&mut realm, "getterRejected")?, "true");

        eval(
            &mut realm,
            "var same = Promise.resolve(11); var sameResult = Promise.resolve(same) === same; var rejectedReason = ''; Promise.reject('why').catch(function(reason) { rejectedReason = reason; });",
        )?;
        assert_eq!(
            eval(&mut realm, "sameResult && rejectedReason === 'why'")?,
            "true"
        );

        eval(
            &mut realm,
            "var fulfillPass = 0; Promise.resolve(4).then().then(function(v) { fulfillPass = v; });",
        )?;
        assert_eq!(eval(&mut realm, "fulfillPass")?, "4");

        eval(
            &mut realm,
            "var plain = { then: 1 }; var plainSame = false; Promise.resolve(plain).then(function(v) { plainSame = v === plain; });",
        )?;
        assert_eq!(eval(&mut realm, "plainSame")?, "true");

        eval(
            &mut realm,
            "var thenThrow = ''; var throwingThenable = { then: function() { throw 'thenfail'; } }; Promise.resolve(throwingThenable).catch(function(reason) { thenThrow = reason; });",
        )?;
        assert_eq!(eval(&mut realm, "thenThrow")?, "thenfail");

        eval(
            &mut realm,
            "var thenReject = ''; var rejectingThenable = { then: function(resolve, reject) { reject('no'); } }; Promise.resolve(rejectingThenable).catch(function(reason) { thenReject = reason; });",
        )?;
        assert_eq!(eval(&mut realm, "thenReject")?, "no");

        eval(
            &mut realm,
            "var innerResolve; var innerPending = new Promise(function(resolve) { innerResolve = resolve; }); var adoptedValue = 0; var adopting = new Promise(function(resolve) { resolve(innerPending); }); adopting.then(function(v) { adoptedValue = v; }); innerResolve(12);",
        )?;
        assert_eq!(eval(&mut realm, "adoptedValue")?, "12");

        eval(
            &mut realm,
            "var pendingOrder = []; var resolveOrdered; var ordered = new Promise(function(resolve) { resolveOrdered = resolve; }); ordered.then(function(v) { pendingOrder.push('first' + v); }); ordered.then(function(v) { pendingOrder.push('second' + v); }); resolveOrdered(1);",
        )?;
        assert_eq!(
            eval(&mut realm, "pendingOrder.join(',')")?,
            "first1,second1"
        );

        eval(
            &mut realm,
            "var boundOut = 0; var extracted; var boundPromise = new Promise(function(resolve) { extracted = resolve; }); boundPromise.then(function(v) { boundOut = v; }); var boundResolve = extracted.bind(undefined); boundResolve(6);",
        )?;
        assert_eq!(eval(&mut realm, "boundOut")?, "6");
        Ok(())
    }

    #[test]
    fn promise_errors_brands_and_checkpoint_after_abrupt_completion() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.3.1, §27.2.5.4, and §27.2.4.6–7.
        for source in [
            "Promise(function(resolve) { resolve(1); })",
            "new Promise(1)",
            "new Promise()",
            "Promise.prototype.then.call({}, function() {}, function() {})",
            "Promise.prototype.then.call(Promise.prototype, function() {}, function() {})",
            "Promise.resolve.call(1, 1)",
            "Promise.reject.call(1, 1)",
        ] {
            assert_throws(&mut realm, source, "TypeError")?;
        }
        assert_eq!(
            eval(
                &mut realm,
                "Object.prototype.toString.call(Promise.resolve(1))"
            )?,
            "[object Promise]"
        );
        assert_eq!(
            eval(
                &mut realm,
                "Promise.resolve.call(Promise, 4) instanceof Promise"
            )?,
            "true"
        );

        match realm.eval("var abruptCheckpoint = false; Promise.resolve(1).then(function() { abruptCheckpoint = true; }); throw 'script';") {
            Err(VmError::Exception { .. }) => {}
            other => {
                return Err(VmError::Host(format!(
                    "expected script exception, got {other:?}"
                )));
            }
        }
        assert_eq!(eval(&mut realm, "abruptCheckpoint")?, "true");
        Ok(())
    }

    #[test]
    fn promise_reactions_survive_snapshot_and_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.2.1. The queued reaction graph is ordinary GC data:
        // promise, handler closure environment, capability, and derived promise all
        // remain strongly connected across snapshot and moving collection.
        eval(
            &mut realm,
            "var resolveLater; var suffix = '!'; var observed = ''; var pending = new Promise(function(resolve) { resolveLater = resolve; }); var derived = pending.then(function(v) { observed = String(v) + suffix; return v + 1; }); var chainedValue = 0; derived.then(function(v) { chainedValue = v; });",
        )?;
        let saved = realm.snapshot()?;
        eval(
            &mut realm,
            "for (var i = 0; i < 40; i++) { var garbage = { index: i, values: [i, i + 1] }; } garbage = null;",
        )?;
        realm.restore(&saved)?;
        realm.collect_minor()?;
        eval(&mut realm, "resolveLater(9);")?;
        assert_eq!(eval(&mut realm, "observed")?, "9!");
        assert_eq!(eval(&mut realm, "chainedValue")?, "10");
        realm.collect_major()?;
        assert_eq!(
            eval(
                &mut realm,
                "pending instanceof Promise && derived instanceof Promise && observed === '9!' && chainedValue === 10"
            )?,
            "true"
        );

        eval(
            &mut realm,
            "var keptResolve; var captured = new Promise(function(resolve) { keptResolve = resolve; }); var capturedValue = 0; captured.then(function(v) { capturedValue = v; });",
        )?;
        let resolving_snapshot = realm.snapshot()?;
        realm.restore(&resolving_snapshot)?;
        realm.collect_minor()?;
        eval(&mut realm, "keptResolve(42);")?;
        assert_eq!(eval(&mut realm, "capturedValue")?, "42");
        Ok(())
    }

    #[test]
    fn promise_all_statics_and_receiver() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.1, §27.2.4.2, §27.2.4.3, §27.2.4.5, §27.2.4.8, §27.2.4.9.
        assert_eq!(
            eval(
                &mut realm,
                "typeof Promise.all === 'function' && typeof Promise.allSettled === 'function' && typeof Promise.any === 'function' && typeof Promise.race === 'function' && typeof Promise.try === 'function' && typeof Promise.withResolvers === 'function' && typeof Promise.prototype.finally === 'function' && Promise.all.length === 1 && Promise.withResolvers.length === 0 && Promise.prototype.finally.length === 1",
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn promise_all_fulfillment_rejection_and_iteration() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.1 and §27.2.4.1.2.
        eval(
            &mut realm,
            "var allOut = ''; Promise.all([Promise.resolve(1), 2, Promise.resolve(3)]).then(function(values) { allOut = values.join(',') + '|' + values.length; });",
        )?;
        assert_eq!(eval(&mut realm, "allOut")?, "1,2,3|3");

        eval(
            &mut realm,
            "var emptyAll = ''; Promise.all([]).then(function(values) { emptyAll = Array.isArray(values) && values.length === 0 ? 'empty' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "emptyAll")?, "empty");

        eval(
            &mut realm,
            "var allReject = ''; Promise.all([Promise.resolve(1), Promise.reject('boom'), Promise.reject('late')]).then(function() { allReject = 'fulfilled'; }, function(reason) { allReject = 'rejected:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "allReject")?, "rejected:boom");

        // Index order is preserved even when a later element settles first.
        eval(
            &mut realm,
            "var resolvers = []; var orderOut = ''; var pending = [new Promise(function(res) { resolvers.push(res); }), new Promise(function(res) { resolvers.push(res); })]; Promise.all(pending).then(function(values) { orderOut = values.join(','); }); resolvers[1]('second'); resolvers[0]('first');",
        )?;
        assert_eq!(eval(&mut realm, "orderOut")?, "first,second");

        // Sparse input arrays still contribute holes as undefined elements.
        eval(
            &mut realm,
            "var sparseOut = ''; Promise.all([, 7]).then(function(values) { sparseOut = String(values.length) + ':' + String(values[0] === undefined) + ':' + String(values[1]); });",
        )?;
        assert_eq!(eval(&mut realm, "sparseOut")?, "2:true:7");

        // Custom iterables are consumed through their own iterator protocol.
        eval(
            &mut realm,
            "var custom = { }; custom[Symbol.iterator] = function() { var index = 0; return { next: function() { index += 1; return index <= 2 ? { value: index * 10, done: false } : { value: undefined, done: true }; } }; }; var customOut = ''; Promise.all(custom).then(function(values) { customOut = values.join(','); });",
        )?;
        assert_eq!(eval(&mut realm, "customOut")?, "10,20");

        // A non-iterable argument rejects the result promise instead of throwing.
        eval(
            &mut realm,
            "var nonIter = ''; var captured = Promise.all(5); captured.then(function() { nonIter = 'fulfilled'; }, function(error) { nonIter = error instanceof TypeError ? 'typeerror' : 'other'; });",
        )?;
        assert_eq!(eval(&mut realm, "nonIter")?, "typeerror");
        assert_eq!(eval(&mut realm, "captured instanceof Promise")?, "true");

        // Iterator closing: a next() method throwing mid-iteration rejects with the
        // original error and still calls return (ECMA-262 §7.4.11).
        eval(
            &mut realm,
            "var closed = 'no'; var evilIter = { }; evilIter[Symbol.iterator] = function() { var index = 0; return { next: function() { index += 1; if (index === 1) { return { value: 1, done: false }; } throw new TypeError('nextfail'); }, 'return': function() { closed = 'yes'; return {}; } }; }; var evilOut = ''; Promise.all(evilIter).then(function() { evilOut = 'fulfilled'; }, function(error) { evilOut = error instanceof TypeError && error.message === 'nextfail' ? 'typeerror' : 'other'; });",
        )?;
        assert_eq!(eval(&mut realm, "evilOut")?, "typeerror");
        assert_eq!(eval(&mut realm, "closed")?, "yes");

        // A thenable whose then property is not callable is a plain value.
        eval(
            &mut realm,
            "var plainThenable = ''; Promise.all([{ then: 5 }]).then(function(values) { plainThenable = typeof values[0] === 'object' && values[0].then === 5 ? 'plain' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "plainThenable")?, "plain");

        // A throwing done getter sets [[Done]], so the iterator is NOT closed.
        eval(
            &mut realm,
            "var closedTwo = 'no'; var doneIter = { }; doneIter[Symbol.iterator] = function() { return { next: function() { return { get done() { throw new TypeError('done'); }, value: 1 }; }, 'return': function() { closedTwo = 'yes'; return {}; } }; }; var doneOut = ''; Promise.all(doneIter).then(function() { doneOut = 'fulfilled'; }, function(error) { doneOut = error.message; });",
        )?;
        assert_eq!(eval(&mut realm, "doneOut")?, "done");
        assert_eq!(eval(&mut realm, "closedTwo")?, "no");
        Ok(())
    }

    #[test]
    fn promise_all_settled_shape_and_never_rejects() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.2 and §27.2.4.2.1.
        eval(
            &mut realm,
            "var settledOut = ''; Promise.allSettled([Promise.resolve(1), Promise.reject('no'), 3]).then(function(values) { settledOut = values.map(function(entry) { var extra = entry.status === 'fulfilled' ? entry.value : entry.reason; return entry.status + ':' + extra; }).join('|'); });",
        )?;
        assert_eq!(
            eval(&mut realm, "settledOut")?,
            "fulfilled:1|rejected:no|fulfilled:3"
        );
        eval(
            &mut realm,
            "var settledEmpty = ''; Promise.allSettled([]).then(function(values) { settledEmpty = values.length === 0 ? 'empty' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "settledEmpty")?, "empty");
        Ok(())
    }

    #[test]
    fn promise_any_aggregate_error_and_first_fulfillment() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.3, §27.2.4.3.1, and §20.5.7.
        eval(
            &mut realm,
            "var anyOut = ''; Promise.any([Promise.reject('x'), Promise.resolve('win'), Promise.resolve('late')]).then(function(value) { anyOut = 'ok:' + value; }, function() { anyOut = 'rejected'; });",
        )?;
        assert_eq!(eval(&mut realm, "anyOut")?, "ok:win");

        eval(
            &mut realm,
            "var anyErr = ''; Promise.any([Promise.reject('a'), Promise.reject('b')]).then(function() { anyErr = 'fulfilled'; }, function(error) { anyErr = (error instanceof AggregateError) + '|' + error.name + '|' + error.errors.join(',') + '|' + error.message; });",
        )?;
        assert_eq!(eval(&mut realm, "anyErr")?, "true|AggregateError|a,b|");

        eval(
            &mut realm,
            "var anyEmpty = ''; Promise.any([]).then(function() { anyEmpty = 'fulfilled'; }, function(error) { anyEmpty = (error instanceof AggregateError) && error.errors.length === 0 ? 'empty' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "anyEmpty")?, "empty");
        Ok(())
    }

    #[test]
    fn promise_race_first_settlement_and_pending() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.5 and §27.2.4.5.1.
        eval(
            &mut realm,
            "var raceOut = ''; Promise.race([Promise.resolve('fast'), new Promise(function() {})]).then(function(value) { raceOut = 'ok:' + value; });",
        )?;
        assert_eq!(eval(&mut realm, "raceOut")?, "ok:fast");

        eval(
            &mut realm,
            "var raceReject = ''; Promise.race([new Promise(function() {}), Promise.reject('first')]).then(function() { raceReject = 'fulfilled'; }, function(reason) { raceReject = 'no:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "raceReject")?, "no:first");

        eval(
            &mut realm,
            "var racePend = 'pending'; Promise.race([]).then(function() { racePend = 'fulfilled'; }, function() { racePend = 'rejected'; });",
        )?;
        assert_eq!(eval(&mut realm, "racePend")?, "pending");

        // Values pass through promiseResolve: non-promise values participate.
        eval(
            &mut realm,
            "var racePlain = ''; Promise.race([9]).then(function(value) { racePlain = String(value); });",
        )?;
        assert_eq!(eval(&mut realm, "racePlain")?, "9");
        Ok(())
    }

    #[test]
    fn promise_try_with_resolvers_surface() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.4.8. A throwing callback rejects; arguments pass through.
        eval(
            &mut realm,
            "var tryOut = ''; Promise.try(function(a, b) { return a + b; }, 2, 3).then(function(value) { tryOut = String(value); });",
        )?;
        assert_eq!(eval(&mut realm, "tryOut")?, "5");

        eval(
            &mut realm,
            "var tryThrow = ''; Promise.try(function() { throw 'sync'; }).then(function() { tryThrow = 'fulfilled'; }, function(reason) { tryThrow = 'caught:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "tryThrow")?, "caught:sync");

        // A non-callable callback is a rejection, not a synchronous throw.
        eval(
            &mut realm,
            "var tryNonCallable = ''; var tryResult = Promise.try(5); tryResult.then(function() { tryNonCallable = 'fulfilled'; }, function(error) { tryNonCallable = error instanceof TypeError ? 'typeerror' : 'other'; });",
        )?;
        assert_eq!(eval(&mut realm, "tryNonCallable")?, "typeerror");

        // Returned thenables are adopted through PromiseResolve.
        eval(
            &mut realm,
            "var tryThenable = ''; Promise.try(function() { return Promise.resolve('deep'); }).then(function(value) { tryThenable = value; });",
        )?;
        assert_eq!(eval(&mut realm, "tryThenable")?, "deep");

        // Spec: ECMA-262 §27.2.4.9.
        eval(
            &mut realm,
            "var wr = Promise.withResolvers(); var wrOut = ''; wr.promise.then(function(value) { wrOut = 'res:' + value; }); wr.resolve('go');",
        )?;
        assert_eq!(eval(&mut realm, "wrOut")?, "res:go");
        assert_eq!(
            eval(
                &mut realm,
                "wr.promise instanceof Promise && typeof wr.resolve === 'function' && typeof wr.reject === 'function'",
            )?,
            "true"
        );
        eval(
            &mut realm,
            "var wr2 = Promise.withResolvers(); var wrReject = ''; wr2.promise.then(function() { wrReject = 'fulfilled'; }, function(reason) { wrReject = 'rej:' + reason; }); wr2.reject('stop');",
        )?;
        assert_eq!(eval(&mut realm, "wrReject")?, "rej:stop");
        Ok(())
    }

    #[test]
    fn promise_finally_passthrough_and_override() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §27.2.5.3.
        eval(
            &mut realm,
            "var finOut = []; Promise.resolve(7).finally(function() { finOut.push('cleanup'); }).then(function(value) { finOut.push('value:' + value); });",
        )?;
        assert_eq!(eval(&mut realm, "finOut.join(',')")?, "cleanup,value:7");

        eval(
            &mut realm,
            "var finRej = ''; Promise.reject('bad').finally(function() {}).then(function() { finRej = 'fulfilled'; }, function(reason) { finRej = 'rejected:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "finRej")?, "rejected:bad");

        // A throwing onFinally overrides the original settlement.
        eval(
            &mut realm,
            "var finThrow = ''; Promise.resolve(1).finally(function() { throw 'override'; }).then(function() { finThrow = 'fulfilled'; }, function(reason) { finThrow = 'rej:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "finThrow")?, "rej:override");

        // A promise returned from onFinally is awaited before passthrough.
        eval(
            &mut realm,
            "var finWait = 'early'; Promise.resolve('v').finally(function() { return Promise.resolve('ignored'); }).then(function(value) { finWait = 'value:' + value; });",
        )?;
        assert_eq!(eval(&mut realm, "finWait")?, "value:v");

        // A rejected promise returned from onFinally overrides fulfillment.
        eval(
            &mut realm,
            "var finChainRej = ''; Promise.resolve(1).finally(function() { return Promise.reject('chain'); }).then(function() { finChainRej = 'fulfilled'; }, function(reason) { finChainRej = 'rej:' + reason; });",
        )?;
        assert_eq!(eval(&mut realm, "finChainRej")?, "rej:chain");

        // Non-callable onFinally is passed through directly.
        eval(
            &mut realm,
            "var finNonCallable = ''; Promise.resolve(4).finally(undefined).then(function(value) { finNonCallable = String(value); });",
        )?;
        assert_eq!(eval(&mut realm, "finNonCallable")?, "4");

        // The receiver check is IsObject: primitives are rejected synchronously.
        assert!(
            eval(
                &mut realm,
                "Promise.prototype.finally.call(5, function() {})"
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn async_from_sync_iterator_closes_on_rejected_value_promises() -> Result<(), VmError> {
        let mut realm = realm()?;
        // `for await` reaches the sync iterable through the async-from-sync
        // wrapper, whose continuation closes the sync iterator when an
        // unfinished result's value promise rejects (ECMA-262 §27.1.4.4
        // `closeOnRejection`).
        eval(
            &mut realm,
            "var log = []; var counter = { [Symbol.iterator]() { return { next() { return { value: Promise.reject('boom'), done: false }; }, return() { log.push('close'); return { value: undefined, done: true }; } }; } }; (async function() { try { for await (var x of counter); } catch (e) { log.push('caught:' + e); } })();",
        )?;
        assert_eq!(eval(&mut realm, "log.join('|')")?, "close|caught:boom");
        // `yield*` inlines the same wrapper for sync iterables: the rejected
        // value promise closes the inner iterator and rejects the queue head.
        eval(
            &mut realm,
            "var log2 = []; function Reject() {} var inner = { [Symbol.iterator]() { return { next() { return { value: Promise.reject(new Reject()), done: false }; }, return() { log2.push('close'); return { done: true }; } }; } }; async function* g() { yield* inner; } var gi = g(); var seen; gi.next().then(function() { log2.push('fulfilled'); }, function(e) { seen = e; log2.push('rejected:' + (e instanceof Reject)); }); gi.next().then(function(r) { log2.push('after:' + r.done + ':' + r.value); });",
        )?;
        assert_eq!(
            eval(&mut realm, "log2.join('|')")?,
            "close|rejected:true|after:true:undefined"
        );
        // A poisoned result wrapper (`PromiseResolve` throws) closes the
        // sync iterator and rejects with the poison reason, not a TypeError.
        eval(
            &mut realm,
            "var log3 = []; function Poison() {} var poison = new Poison(); var bad = { [Symbol.iterator]() { return { next() { var p = Promise.resolve('FAIL'); Object.defineProperty(p, 'constructor', { get: function() { throw poison; } }); return { value: p, done: false }; }, return() { log3.push('close'); return { done: true }; } }; } }; async function* g2() { yield* bad; } g2().next().then(function() { log3.push('fulfilled'); }, function(e) { log3.push(e === poison ? 'poison' : 'other'); });",
        )?;
        assert_eq!(eval(&mut realm, "log3.join('|')")?, "close|poison");
        Ok(())
    }

    #[test]
    fn async_from_sync_iterator_delegated_return_and_throw_close() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A delegated return completion awaits the inner result's value before
        // the return completion resumes the generator (ECMA-262 §14.4.4
        // YieldDelegate, async kind).
        eval(
            &mut realm,
            "var obj = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { return { value: Promise.resolve(42), done: true }; } }; } }; async function* g() { yield* obj; } var gi = g(); var out = []; gi.next().then(function() { return gi.return(); }).then(function(r) { out.push(r.done + ':' + r.value); });",
        )?;
        assert_eq!(eval(&mut realm, "out.join('|')")?, "true:42");
        // A missing sync `throw` closes the iterator with a normal completion;
        // an abrupt close replaces the mandated TypeError.
        eval(
            &mut realm,
            "var log = []; function CloseError() {} var closeError = new CloseError(); var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, get return() { log.push('get'); throw closeError; } }; } }; async function* h() { yield* it; } var hi = h(); var err; hi.next().then(function() { return hi.throw('nope'); }).then(function() { log.push('fulfilled'); }, function(e) { err = e; log.push(e === closeError ? 'close-error' : 'other'); });",
        )?;
        assert_eq!(eval(&mut realm, "log.join('|')")?, "get|close-error");
        // A clean close still raises the fresh TypeError that reports the
        // protocol violation.
        eval(
            &mut realm,
            "var log2 = []; var clean = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { log2.push('close'); return { done: true }; } }; } }; async function* k() { yield* clean; } var ki = k(); ki.next().then(function() { return ki.throw('nope'); }).then(function() { log2.push('fulfilled'); }, function(e) { log2.push(e instanceof TypeError ? 'type-error' : 'other'); });",
        )?;
        assert_eq!(eval(&mut realm, "log2.join('|')")?, "close|type-error");
        Ok(())
    }

    #[test]
    fn aggregate_error_constructor_shape_and_iterable() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §20.5.7.1.1 and §20.5.7.3–4.
        assert_eq!(
            eval(
                &mut realm,
                "typeof AggregateError === 'function' && AggregateError.length === 2 && Object.getPrototypeOf(AggregateError.prototype) === Error.prototype",
            )?,
            "true"
        );
        eval(
            &mut realm,
            "var agg = new AggregateError([1, 2], 'msg'); var aggOut = (agg instanceof AggregateError) + '|' + (agg instanceof Error) + '|' + agg.name + '|' + agg.message + '|' + agg.errors.join(',') + '|' + Object.keys(agg).join(',');",
        )?;
        assert_eq!(
            eval(&mut realm, "aggOut")?,
            "true|true|AggregateError|msg|1,2|"
        );

        // errors is non-enumerable but writable and configurable.
        assert_eq!(
            eval(
                &mut realm,
                "var aggAttrs = ''; agg.errors = [9]; var rewrote = agg.errors[0] === 9; delete agg.errors; var deleted = agg.errors === undefined; aggAttrs = rewrote && deleted && Object.keys(agg).indexOf('errors') === -1 ? 'ok' : 'bad'; aggAttrs",
            )?,
            "ok"
        );

        // message omitted: no own message property; inherited "" surfaces.
        eval(
            &mut realm,
            "var aggNoMsg = new AggregateError([]); var aggNoMsgOut = Object.prototype.hasOwnProperty.call(aggNoMsg, 'message') === false && aggNoMsg.message === '' ? 'ok' : 'bad';",
        )?;
        assert_eq!(eval(&mut realm, "aggNoMsgOut")?, "ok");

        // cause is installed from options.
        eval(
            &mut realm,
            "var aggCause = new AggregateError([], 'm', { cause: 'why' }); var aggCauseOut = aggCause.cause;",
        )?;
        assert_eq!(eval(&mut realm, "aggCauseOut")?, "why");

        // Called as a plain function the constructor still constructs.
        eval(
            &mut realm,
            "var aggCall = AggregateError([3]); var aggCallOut = aggCall instanceof AggregateError && aggCall.errors[0] === 3 ? 'ok' : 'bad';",
        )?;
        assert_eq!(eval(&mut realm, "aggCallOut")?, "ok");

        // Non-iterable errors argument throws a TypeError synchronously.
        assert!(eval(&mut realm, "new AggregateError(5)").is_err());
        Ok(())
    }

    #[test]
    fn promise_species_constructor_lookup_and_fallback() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Spec: ECMA-262 §7.3.22. The constructor property is read; undefined falls
        // back to the intrinsic; a non-object constructor throws a TypeError.
        // Constructor undefined falls back to %Promise% without throwing.
        eval(
            &mut realm,
            "var speciesFallback = ''; var noCtor = Promise.resolve(9); Object.defineProperty(noCtor, 'constructor', { value: undefined, writable: true, configurable: true }); noCtor.then(function(value) { speciesFallback = 'ran:' + value; });",
        )?;
        assert_eq!(eval(&mut realm, "speciesFallback")?, "ran:9");
        eval(
            &mut realm,
            "var speciesError = 'notyet'; var badCtor = Promise.resolve(1); Object.defineProperty(badCtor, 'constructor', { value: 5, writable: true, configurable: true }); try { badCtor.then(function() {}); } catch (error) { speciesError = error instanceof TypeError ? 'typeerror' : 'other'; }",
        )?;
        assert_eq!(eval(&mut realm, "speciesError")?, "typeerror");

        // The inherited species getter makes a subclass the derived-promise constructor.
        eval(
            &mut realm,
            "class SubC extends Promise {} var subDerived = new SubC(function(res) { res(1); }).then(function(v) { return v; }); var subDerivedOut = (subDerived instanceof Promise) && (subDerived instanceof SubC) ? 'ok' : 'bad';",
        )?;
        assert_eq!(eval(&mut realm, "subDerivedOut")?, "ok");

        // Null species selects the intrinsic %Promise%; any other non-constructor
        // value is a TypeError.
        eval(
            &mut realm,
            "class SubNull extends Promise {} Object.defineProperty(SubNull, Symbol.species, { value: null }); var nullDerived = new SubNull(function(res) { res(1); }).then(function(v) { return v; }); var nullSpeciesOut = (nullDerived instanceof Promise) && !(nullDerived instanceof SubNull) ? 'ok' : 'bad';",
        )?;
        assert_eq!(eval(&mut realm, "nullSpeciesOut")?, "ok");
        eval(
            &mut realm,
            "class SubBadSpecies extends Promise {} Object.defineProperty(SubBadSpecies, Symbol.species, { value: 5 }); var badSpeciesOut = 'notyet'; try { new SubBadSpecies(function(res) { res(1); }).then(function(v) { return v; }); } catch (error) { badSpeciesOut = error instanceof TypeError ? 'typeerror' : 'other'; }",
        )?;
        assert_eq!(eval(&mut realm, "badSpeciesOut")?, "typeerror");
        Ok(())
    }

    #[test]
    fn promise_combinators_survive_snapshot_and_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Combinator state cells and element closures must survive checkpoints.
        eval(
            &mut realm,
            "var comboResolvers = []; var comboOut = ''; var comboPending = [new Promise(function(res) { comboResolvers.push(res); }), new Promise(function(res) { comboResolvers.push(res); })]; Promise.all(comboPending).then(function(values) { comboOut = values.join('+'); });",
        )?;
        let saved = realm.snapshot()?;
        realm.restore(&saved)?;
        eval(&mut realm, "comboResolvers[0]('alpha')")?;
        realm.collect_minor()?;
        eval(&mut realm, "comboResolvers[1]('beta')")?;
        assert_eq!(eval(&mut realm, "comboOut")?, "alpha+beta");

        // finally chains survive too.
        eval(
            &mut realm,
            "var finRes; var finSnap = ''; new Promise(function(res) { finRes = res; }).finally(function() {}).then(function(value) { finSnap = 'done:' + value; });",
        )?;
        let saved_two = realm.snapshot()?;
        realm.restore(&saved_two)?;
        eval(&mut realm, "finRes('through')")?;
        assert_eq!(eval(&mut realm, "finSnap")?, "done:through");
        realm.collect_major()?;
        assert_eq!(eval(&mut realm, "finSnap")?, "done:through");
        Ok(())
    }

    #[test]
    fn inherited_empty_array_index_setter_does_not_recurse() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "Object.defineProperty(Array.prototype, 0, { set: function() {} }); var a = []; a[0] = 42;",
        )?;
        // The inherited setter is terminal: it does not create an own element
        // on the receiver, and the empty setter invocation completes normally.
        assert_eq!(eval(&mut realm, "typeof a[0]")?, "undefined");
        Ok(())
    }

    #[test]
    fn inherited_array_index_setter_is_called_once_with_receiver() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var calls = 0; var receiverOk = false; var thrownOk = false; var a = []; Object.defineProperty(Array.prototype, 0, { set: function(value) { calls++; receiverOk = this === a && value === 42; throw 'boom'; }, configurable: true }); try { a[0] = 42; } catch (error) { thrownOk = error === 'boom'; }",
        )?;
        assert_eq!(
            eval(
                &mut realm,
                "calls === 1 && receiverOk && thrownOk && a[0] === undefined"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn promise_combinator_result_arrays_bypass_index_setters() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var setterCalls = 0; Object.defineProperty(Array.prototype, 0, { set: function() { setterCalls++; }, configurable: true }); var allOut = 'pending'; Promise.all([42]).then(function(values) { allOut = setterCalls === 0 && values[0] === 42 && values.length === 1 ? 'ok' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "allOut")?, "ok");
        eval(
            &mut realm,
            "setterCalls = 0; var settledOut = 'pending'; Promise.allSettled([43]).then(function(values) { settledOut = setterCalls === 0 && values[0].status === 'fulfilled' && values[0].value === 43 && values.length === 1 ? 'ok' : 'bad'; });",
        )?;
        assert_eq!(eval(&mut realm, "settledOut")?, "ok");
        Ok(())
    }

    #[test]
    fn spec_internal_array_creation_bypasses_index_setters() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var setterCalls = 0; Object.defineProperty(Array.prototype, 0, { set: function() { setterCalls++; }, configurable: true }); var literal = [1]; var constructed = Array('x'); var keys = Object.keys({a: 1}); var mapped = [2].map(function(value) { return value; }); var internalOk = literal[0] === 1 && constructed[0] === 'x' && keys[0] === 'a' && mapped[0] === 2 && setterCalls === 0;",
        )?;
        assert_eq!(eval(&mut realm, "internalOk")?, "true");
        Ok(())
    }

    #[test]
    fn object_result_objects_bypass_inherited_data_setters() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var source = { resultKey: 9 }; var setterCalls = 0; function countedSetter() { setterCalls++; } var setterDesc = Object.create(null); setterDesc.set = countedSetter; setterDesc.configurable = true; Object.defineProperty(Object.prototype, 'resultKey', setterDesc); Object.defineProperty(Array.prototype, '0', setterDesc); Object.defineProperty(Object.prototype, 'value', setterDesc); var descriptor = Object.getOwnPropertyDescriptor(source, 'resultKey'); var descriptors = Object.getOwnPropertyDescriptors(source); var entries = Object.entries(source); var values = Object.values(source); var reflectDescriptor = Reflect.getOwnPropertyDescriptor(source, 'resultKey'); var ownKeys = Reflect.ownKeys(source); var objectResultsOk = setterCalls === 0 && descriptor.value === 9 && descriptors.resultKey.value === 9 && entries[0][0] === 'resultKey' && entries[0][1] === 9 && values[0] === 9 && reflectDescriptor.value === 9 && ownKeys[0] === 'resultKey';",
        )?;
        assert_eq!(eval(&mut realm, "objectResultsOk")?, "true");
        Ok(())
    }

    #[test]
    fn with_call_resolves_a_proxy_binding_once() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A missing with-binding consults `has` once and does not read
        // @@unscopables (ECMA-262 object-environment HasBinding).
        assert_eq!(
            eval(
                &mut realm,
                "var log = []; var proxy = new Proxy({}, { has(t, pk) { log.push('has:' + String(pk)); return Reflect.has(t, pk); }, get(t, pk, r) { log.push('get:' + String(pk)); return Reflect.get(t, pk, r); } }); with (proxy) { Object(); } log.join(',')"
            )?,
            "has:Object"
        );
        // A present binding is HasBinding (`has`, then @@unscopables) followed
        // by one GetBindingValue (`has`, then `get`). The call does not
        // resolve the name a second time.
        assert_eq!(
            eval(
                &mut realm,
                "log = []; var present = new Proxy({ Object }, { has(t, pk) { log.push('has:' + String(pk)); return Reflect.has(t, pk); }, get(t, pk, r) { log.push('get:' + String(pk)); return Reflect.get(t, pk, r); } }); with (present) { Object(); } log.join(',')"
            )?,
            "has:Object,get:Symbol(Symbol.unscopables),has:Object,get:Object"
        );
        Ok(())
    }

    #[test]
    fn module_for_await_using_disposes_each_iteration_binding() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Each iteration gets its own binding, and `@@asyncDispose` runs
        // before the next iteration's body. A shared binding would make every
        // closure return the last id, and disposal after the loop would leave
        // the second body seeing an empty log.
        let result = realm.eval_module(
            "var log = [];
            function resource(id) {
              return { id: id, [Symbol.asyncDispose]() { log.push('d' + id); } };
            }
            var seen = [];
            var closed = [];
            for (await using x of [resource(1), resource(2), resource(3)]) {
              seen.push(log.join('-') + ':b' + x.id);
              closed.push(function () { return x.id; });
            }
            seen.join(',') + '|' + log.join(',') + '|' + closed[0]() + closed[1]() + closed[2]()",
        )?;
        assert_eq!(result.value, ":b1,d1:b2,d1-d2:b3|d1,d2,d3|123");
        Ok(())
    }

    #[test]
    fn shadow_realm_has_spec_shape_and_validates_its_receiver() -> Result<(), VmError> {
        let mut realm = shadow_realm_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var descriptor = Object.getOwnPropertyDescriptor(globalThis, 'ShadowRealm');
                 [descriptor.enumerable, descriptor.writable, descriptor.configurable,
                  ShadowRealm.length, ShadowRealm.name].join(',')"
            )?,
            "false,true,true,0,ShadowRealm"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var evaluateDescriptor = Object.getOwnPropertyDescriptor(ShadowRealm.prototype, 'evaluate');
                 [evaluateDescriptor.enumerable, evaluateDescriptor.writable,
                  ShadowRealm.prototype.evaluate.length, ShadowRealm.prototype.evaluate.name].join(',')"
            )?,
            "false,true,1,evaluate"
        );
        assert_eq!(
            eval(
                &mut realm,
                "Object.getPrototypeOf(new ShadowRealm()) === ShadowRealm.prototype"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { ShadowRealm(); 'called' } catch (e) { e instanceof TypeError }"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { new ShadowRealm.prototype.evaluate(''); 'constructed' }
                 catch (e) { e instanceof TypeError }"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "try { ShadowRealm.prototype.evaluate.call({}, '1'); 'ran' }
                 catch (e) { e instanceof TypeError }"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn shadow_realm_evaluate_crosses_primitives_and_wraps_errors() -> Result<(), VmError> {
        let mut realm = shadow_realm_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var sr = new ShadowRealm(); sr.evaluate('1 + 1')"
            )?,
            "2"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var inner = new ShadowRealm(); inner.evaluate('var probe = 5; typeof probe')"
            )?,
            "number"
        );
        // The script's `var` binding lives in the ShadowRealm's own global.
        assert_eq!(eval(&mut realm, "typeof probe")?, "undefined");
        assert_eq!(
            eval(
                &mut realm,
                "var objects = new ShadowRealm();
                 try { objects.evaluate('globalThis'); 'returned' }
                 catch (e) { e.name + ':' + (e instanceof TypeError) }"
            )?,
            "TypeError:true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var badSyntax = new ShadowRealm();
                 try { badSyntax.evaluate('...'); 'parsed' } catch (e) { e.name }"
            )?,
            "SyntaxError"
        );
        // A throw from inside the realm becomes a caller-realm TypeError.
        assert_eq!(
            eval(
                &mut realm,
                "var throwing = new ShadowRealm();
                 try { throwing.evaluate('throw new RangeError(\"boom\")'); 'normal' }
                 catch (e) { e.name + ':' + (e instanceof TypeError) }"
            )?,
            "TypeError:true"
        );
        Ok(())
    }

    #[test]
    fn shadow_realm_wrapped_functions_round_trip_and_stay_opaque() -> Result<(), VmError> {
        let mut realm = shadow_realm_realm()?;
        assert_eq!(
            eval(
                &mut realm,
                "var sr = new ShadowRealm();
                 var double = sr.evaluate('(x) => x * 2');
                 typeof double + ':' + double(21)"
            )?,
            "function:42"
        );
        // WrappedFunctionCreate derives the wrapper from the caller realm.
        assert_eq!(
            eval(
                &mut realm,
                "Object.getPrototypeOf(double) === Function.prototype"
            )?,
            "true"
        );
        // The target's own properties never cross the boundary, but the
        // function still observes them in its own realm.
        assert_eq!(
            eval(
                &mut realm,
                "var secret = sr.evaluate('function inner() { return inner.hidden; } inner.hidden = 9; inner');
                 secret.hidden === undefined && secret()"
            )?,
            "9"
        );
        // Every crossing creates a new wrapper, even for the same target.
        assert_eq!(
            eval(
                &mut realm,
                "sr.evaluate('function same() {}') !== sr.evaluate('same')"
            )?,
            "true"
        );
        // Callable arguments are wrapped into the target realm; primitives
        // cross unchanged and callable results are wrapped back.
        assert_eq!(
            eval(
                &mut realm,
                "var apply = sr.evaluate('(f, x) => f(x) + 1');
                 apply((n) => n * 3, 4)"
            )?,
            "13"
        );
        // Non-callable objects are rejected in both directions.
        assert_eq!(
            eval(
                &mut realm,
                "try { double({}) } catch (e) { e instanceof TypeError }"
            )?,
            "true"
        );
        assert_eq!(
            eval(
                &mut realm,
                "var leaky = sr.evaluate('() => globalThis');
                 try { leaky() } catch (e) { e instanceof TypeError }"
            )?,
            "true"
        );
        Ok(())
    }

    #[test]
    fn shadow_realm_import_value_uses_the_module_loader() -> Result<(), VmError> {
        let mut realm = shadow_realm_realm()?;
        realm.set_script_referrer("/entry.js");
        realm.set_module_loader(|id| match id {
            "/value.js" => Ok("export var x = 1;".to_owned()),
            "/missing.js" => Ok("export var y = 2;".to_owned()),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/entry.js".to_owned(),
                "const r = new ShadowRealm();
                 const pending = r.importValue('./value.js', 'x');
                 const sync = typeof r;
                 const x = await pending;
                 const after = typeof r;
                 let rejected = false;
                 try { await r.importValue('./missing.js', 'x'); }
                 catch (e) { rejected = e instanceof TypeError; }
                 x + ':' + sync + ':' + after + ':' + rejected"
                    .to_owned(),
            )],
            "/entry.js",
        )?;
        assert_eq!(value.value, "1:object:object:true");
        Ok(())
    }

    /// Spec: proposal-decorators context objects and `addInitializer` timing.
    ///
    /// Static method initializers run after every static method is assigned and
    /// before static fields. Instance method initializers run at construction
    /// before fields. Field initializers returned by decorators chain
    /// closest-first, then that field's extra initializers run. Class extra
    /// initializers run after static fields, with `this` set to the class.
    #[test]
    fn decorator_add_initializer_timing() -> Result<(), VmError> {
        let mut realm = realm()?;
        let log = realm.eval(
            r#"
            var log = [];
            function cls(value, ctx) {
              log.push("cls:" + ctx.kind + ":" + ctx.name + ":" + (ctx.static === undefined));
              ctx.addInitializer(function () { log.push("cls-init:" + this.name + ":" + this.y); });
            }
            function meth(value, ctx) {
              log.push("meth:" + ctx.kind + ":" + ctx.name + ":" + ctx.static + ":" + ctx.private);
              ctx.addInitializer(function () { log.push("meth-init:" + ctx.name); });
              return function () { return value.call(this) + 1; };
            }
            function fld(value, ctx) {
              log.push("fld:" + ctx.kind + ":" + ctx.name + ":" + ctx.static);
              ctx.addInitializer(function () { log.push("fld-extra:" + ctx.name); });
              return function (init) { log.push("fld-wrap:" + ctx.name + ":" + init); return init + 10; };
            }
            function late(value, ctx) {
              var add = ctx.addInitializer;
              return function (init) {
                this.fire = function () { add(function () {}); };
                return init;
              };
            }
            function add1(value, ctx) { return function (v) { return v + 1; }; }
            function mul2(value, ctx) { return function (v) { return v * 2; }; }
            @cls
            class C {
              @fld static y = (log.push("y-expr"), 2);
              @meth static s() { return 1; }
              @meth m() { return 3; }
              @fld x = (log.push("x-expr"), 4);
              @late z = 0;
              @add1 @mul2 w = 3;
            }
            log.push("defined:" + C.y + ":" + C.s());
            var c = new C();
            log.push("made:" + c.x + ":" + c.m() + ":" + c.w);
            var threw = false;
            try { c.fire(); } catch (e) { threw = e instanceof TypeError; }
            log.push("late:" + threw);
            log.join("|")
            "#,
        )?
        .value;
        assert_eq!(
            log,
            "meth:method:s:true:false|\
meth:method:m:false:false|\
fld:field:y:true|\
meth-init:s|\
y-expr|\
fld-wrap:y:2|\
fld-extra:y|\
fld:field:x:false|\
cls:class:C:true|\
cls-init:C:12|\
defined:12:2|\
meth-init:m|\
x-expr|\
fld-wrap:x:4|\
fld-extra:x|\
made:14:4:7|\
late:true"
        );
        let bad = realm.eval("function bad(v, ctx) { return 1; } class B { @bad m() {} }");
        match bad {
            Err(VmError::Exception { name, .. }) if name == "TypeError" => {}
            other => {
                return Err(VmError::Host(format!(
                    "expected TypeError from a method decorator, got {other:?}"
                )));
            }
        }
        assert_eq!(realm.eval("class D { x = 1 } new D().x")?.value, "1");
        Ok(())
    }
}

#[cfg(test)]
mod language_edge_tests {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// A roomier cage for the cross-realm tests: `$262.createRealm` bootstraps
    /// a complete second intrinsic graph, which the narrow shared test cage
    /// cannot hold.
    fn cross_realm() -> Result<Realm, VmError> {
        let mut realm = Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 512 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 8 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })?;
        realm.install_test262_host()?;
        Ok(realm)
    }

    #[test]
    fn new_target_is_rejected_outside_a_function_body() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert!(realm.eval("new.target;").is_err());
        assert!(realm.eval("() => new.target;").is_err());
        // A function body, an arrow inside one, and class initializers all
        // supply the binding (evaluating to undefined without `new`).
        assert_eq!(
            realm
                .eval("function f() { return (() => new.target)(); } typeof f()")?
                .value,
            "undefined"
        );
        assert_eq!(
            realm.eval("class C { x = new.target } new C().x")?.value,
            "undefined"
        );
        assert_eq!(
            realm
                .eval("class D { static { globalThis.t = new.target } } new D(); typeof t")?
                .value,
            "undefined"
        );
        Ok(())
    }

    #[test]
    fn string_relational_order_uses_utf16_code_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        // U+10000 encodes as D800 DC00, so it sorts before U+FFFF.
        assert_eq!(realm.eval(r#""\u{10000}" >= "\uFFFF""#)?.value, "false");
        assert_eq!(realm.eval(r#""\u{10000}" < "\uFFFF""#)?.value, "true");
        Ok(())
    }

    #[test]
    fn script_and_eval_global_binding_attributes() -> Result<(), VmError> {
        let mut realm = realm()?;
        // Classic script declarations are non-configurable data properties.
        assert_eq!(
            realm
                .eval("var scriptVar; Object.getOwnPropertyDescriptor(globalThis, 'scriptVar').configurable")?
                .value,
            "false"
        );
        // Eval-instantiated globals are configurable.
        assert_eq!(
            realm
                .eval("eval('var evalVar;'); Object.getOwnPropertyDescriptor(globalThis, 'evalVar').configurable")?
                .value,
            "true"
        );
        Ok(())
    }

    #[test]
    fn cross_realm_regexp_prototype_brand_is_realm_relative() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        let value = realm
            .eval(
                "var other = $262.createRealm().global;
                 var get = Object.getOwnPropertyDescriptor(RegExp.prototype, 'global').get;
                 var otherGet = Object.getOwnPropertyDescriptor(other.RegExp.prototype, 'global').get;
                 var own = false;
                 var foreignGetter = false;
                 try { get.call(other.RegExp.prototype); } catch (e) { own = e instanceof TypeError; }
                 try { otherGet.call(RegExp.prototype); }
                 catch (e) { foreignGetter = e instanceof other.TypeError; }
                 [own, foreignGetter, other.RegExp.prototype.source,
                  String(get.call(RegExp.prototype))].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,(?:),undefined");
        Ok(())
    }

    #[test]
    fn cross_realm_eval_installs_the_callee_realm_intrinsics() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        // Object literals, arrays, and dynamic functions created by another
        // realm's eval chain through that realm's intrinsics.
        let value = realm
            .eval(
                "var other = $262.createRealm().global;
                 var gen = other.eval('(function* () {})');
                 var array = other.eval('[]');
                 [
                   array instanceof other.Array,
                   other.eval('({})') instanceof other.Object,
                   Object.getPrototypeOf(gen) === Object.getPrototypeOf(other.eval('(function* () {})'))
                 ].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true");
        Ok(())
    }

    #[test]
    fn cross_realm_function_constructor_uses_new_target_realm_prototype() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        let value = realm
            .eval(
                "var a = $262.createRealm().global;
                 a.calls = 0;
                 var b = $262.createRealm().global;
                 var newTarget = new b.Function();
                 newTarget.prototype = null;
                 var fn = Reflect.construct(a.Function, ['calls += 1;'], newTarget);
                 new fn();
                 [
                   Object.getPrototypeOf(fn) === b.Function.prototype,
                   Object.getPrototypeOf(fn.prototype) === a.Object.prototype,
                   a.calls
                 ].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,1");
        Ok(())
    }

    #[test]
    fn immutable_buffer_typed_array_elements_are_frozen() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm
            .eval(
                "var ta = new Uint8Array(new ArrayBuffer(4).transferToImmutable());
                 var desc = Object.getOwnPropertyDescriptor(ta, '0');
                 [
                   desc.writable,
                   desc.configurable,
                   desc.enumerable,
                   Reflect.set(ta, '0', 1),
                   ta[0]
                 ].join(',')",
            )?
            .value;
        assert_eq!(value, "false,false,true,false,0");
        Ok(())
    }

    #[test]
    fn typed_array_from_rejects_immutable_result_before_source_reads() -> Result<(), VmError> {
        let mut realm = realm()?;
        // TypedArrayCreateFromConstructor runs with accessMode ~write~: the
        // array-like source's length is read and the destination constructed,
        // but the immutable backing rejects before any element is visited
        // (immutable-arraybuffer revision of §23.2.2.1).
        let value = realm
            .eval(
                "var calls = [];
                 var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
                 var ctor = function(len) { calls.push('construct(' + len + ')'); return target; };
                 var source = {
                   get length() { calls.push('length'); return 1; },
                   get 0() { calls.push('get 0'); return 8; }
                 };
                 var threw = false;
                 try { Uint8Array.from.call(ctor, source); }
                 catch (e) { threw = e instanceof TypeError; }
                 [threw, calls.join('|')].join(',')",
            )?
            .value;
        assert_eq!(value, "true,length|construct(1)");
        // The iterable path drains the iterator completely, then constructs.
        let value = realm
            .eval(
                "var calls = [];
                 var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
                 var ctor = function(len) { calls.push('construct(' + len + ')'); return target; };
                 var source = {};
                 source[Symbol.iterator] = function() {
                   var step = 0;
                   return {
                     next() {
                       step += 1;
                       return step > 1 ? {done: true} : {done: false, value: 4};
                     }
                   };
                 };
                 var threw = false;
                 try { Uint8Array.from.call(ctor, source); }
                 catch (e) { threw = e instanceof TypeError; }
                 [threw, calls.join('|')].join(',')",
            )?
            .value;
        assert_eq!(value, "true,construct(1)");
        Ok(())
    }

    #[test]
    fn typed_array_of_rejects_immutable_result_before_value_coercion() -> Result<(), VmError> {
        let mut realm = realm()?;
        // `%TypedArray%.of` creates the destination before coercing any
        // element, so the immutable rejection precedes `valueOf`
        // (immutable-arraybuffer §23.2.2.2 step 4).
        let value = realm
            .eval(
                "var target = new Int16Array(new ArrayBuffer(4).transferToImmutable());
                 var coerced = false;
                 var item = { valueOf() { coerced = true; return 1; } };
                 var threw = false;
                 try { Int16Array.of.call(function(len) { return target; }, item); }
                 catch (e) { threw = e instanceof TypeError; }
                 [threw, coerced].join(',')",
            )?
            .value;
        assert_eq!(value, "true,false");
        Ok(())
    }

    #[test]
    fn typed_array_map_rejects_immutable_species_result_before_callback() -> Result<(), VmError> {
        let mut realm = realm()?;
        // TypedArraySpeciesCreate validates its result for write access before
        // the first callback runs (§23.2.3.22 step 5).
        let value = realm
            .eval(
                "var receiver = new Uint8Array([1, 2]);
                 var custom = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
                 receiver.constructor = {};
                 receiver.constructor[Symbol.species] = function(len) { return custom; };
                 var visited = false;
                 var threw = false;
                 try { receiver.map(function() { visited = true; return 0; }); }
                 catch (e) { threw = e instanceof TypeError; }
                 [threw, visited].join(',')",
            )?
            .value;
        assert_eq!(value, "true,false");
        Ok(())
    }

    #[test]
    fn typed_array_reverse_rejects_immutable_backing() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ValidateTypedArray's write gate applies even when the reversal would
        // move no element (§23.2.3.24 step 2).
        let value = realm
            .eval(
                "var threw = false;
                 try { new Uint8Array(new ArrayBuffer(0).transferToImmutable()).reverse(); }
                 catch (e) { threw = e instanceof TypeError; }
                 threw",
            )?
            .value;
        assert_eq!(value, "true");
        Ok(())
    }

    #[test]
    fn uint8array_set_from_encoded_rejects_immutable_backing() -> Result<(), VmError> {
        let mut realm = realm()?;
        // ValidateUint8Array runs with accessMode ~write~ ahead of the string
        // check, so even an empty input throws and no byte is written.
        let value = realm
            .eval(
                "var target = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
                 var results = [];
                 for (var input of ['00', '']) {
                   var threw = false;
                   try { target.setFromHex(input); }
                   catch (e) { threw = e instanceof TypeError; }
                   results.push(threw);
                 }
                 var base64Threw = false;
                 try { target.setFromBase64('AA=='); }
                 catch (e) { base64Threw = e instanceof TypeError; }
                 results.push(base64Threw, target[0], target[1]);
                 results.join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,0,0");
        Ok(())
    }

    #[test]
    fn typed_array_constructor_treats_null_iterator_as_array_like() -> Result<(), VmError> {
        let mut realm = realm()?;
        // GetMethod collapses a null `@@iterator` into undefined, so the
        // argument is consumed through its `length` and indices.
        let value = realm
            .eval(
                "var source = { length: 2, 0: 1, 1: 2 };
                 source[Symbol.iterator] = null;
                 var ta = new Uint8Array(source);
                 [ta.length, ta[0], ta[1]].join(',')",
            )?
            .value;
        assert_eq!(value, "2,1,2");
        Ok(())
    }

    #[test]
    fn typed_array_iteration_captures_next_once() -> Result<(), VmError> {
        let mut realm = realm()?;
        // GetIterator reads the `next` method a single time; re-reading it per
        // step would restart a getter-backed iterator forever.
        let value = realm
            .eval(
                "var reads = 0;
                 var source = {};
                 source[Symbol.iterator] = function() {
                   var step = 0;
                   return {
                     get next() {
                       reads += 1;
                       return function() {
                         step += 1;
                         return step > 3 ? {done: true} : {done: false, value: step};
                       };
                     }
                   };
                 };
                 var ta = new Uint8Array(source);
                 [reads, ta.length, ta[0], ta[2]].join(',')",
            )?
            .value;
        assert_eq!(value, "1,3,1,3");
        Ok(())
    }

    #[test]
    fn cross_realm_call_binds_this_in_the_callee_realm() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        // OrdinaryCallBindThis: a non-strict cross-realm function binds the
        // callee realm's global for a nullish `this` and boxes primitives with
        // the callee realm's wrapper prototypes.
        let value = realm
            .eval(
                "var other = $262.createRealm().global;
                 var fn = new other.Function('return this;');
                 var boxed = fn.call(true);
                 [fn() === other, fn.call(null) === other, boxed instanceof other.Boolean,
                  boxed.constructor === other.Boolean].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true");
        Ok(())
    }

    #[test]
    fn cross_realm_bigint_wrapper_serializes_through_its_own_realm() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        let value = realm
            .eval(
                "var other = $262.createRealm().global;
                 var wrapped = other.Object(other.BigInt(7));
                 var threw = false;
                 try { JSON.stringify(wrapped); } catch (e) { threw = e instanceof TypeError; }
                 other.BigInt.prototype.toJSON = function () { return this.toString(); };
                 [threw, JSON.stringify(wrapped)].join(',')",
            )?
            .value;
        assert_eq!(value, "true,\"7\"");
        Ok(())
    }

    #[test]
    fn cross_realm_error_stack_setter_brands_its_type_error() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        // The stack setter's recursion guard is the same function object, not
        // its native id: another realm's setter runs and brands the TypeError
        // with its own realm, while this realm's own accessor throws here.
        let value = realm
            .eval(
                "var setA = Object.getOwnPropertyDescriptor(Error.prototype, 'stack').set;
                 var other = $262.createRealm().global;
                 var errB = new other.Error('m');
                 setA.call(errB, 'sentinel');
                 var installed = Object.prototype.hasOwnProperty.call(errB, 'stack') && errB.stack === 'sentinel';
                 var threwB = false;
                 try { setA.call(other.Error.prototype, 'x'); } catch (e) { threwB = e instanceof other.TypeError; }
                 var threwA = false;
                 try { setA.call(Error.prototype, 'x'); } catch (e) { threwA = e instanceof TypeError; }
                 [installed, threwB, threwA].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true");
        Ok(())
    }

    #[test]
    fn eval_declarations_are_checked_before_any_binding_is_created() -> Result<(), VmError> {
        let mut realm = realm()?;
        // An existing non-configurable, non-enumerable data property is not a
        // declarable global function, and no earlier declaration is created.
        let result = realm.eval(
            "Object.defineProperty(globalThis, 'locked', {
               value: 0, writable: true, enumerable: false, configurable: false });
             try { eval('var early; function locked() {}'); } catch (e) { e.name }",
        )?;
        assert_eq!(result.value, "TypeError");
        assert_eq!(
            realm.eval("typeof early + ',' + typeof locked")?.value,
            "undefined,number"
        );
        // A non-extensible global rejects a brand-new var binding.
        let result = realm.eval(
            "Object.preventExtensions(globalThis);
             try { eval('var late;'); } catch (e) { e.name }",
        )?;
        assert_eq!(result.value, "TypeError");
        assert_eq!(realm.eval("typeof late")?.value, "undefined");
        Ok(())
    }

    /// ECMA-262 §19.2.6.1.3: an unpaired surrogate is a code unit the decoder
    /// passes through, not an error and not U+FFFD.
    #[test]
    fn uri_decoders_return_unpaired_surrogates_unchanged() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm
            .eval(
                r"var lone = String.fromCharCode(0xD800), low = String.fromCharCode(0xDC00);
                   [decodeURI(lone) === lone,
                    decodeURIComponent(low) === low,
                    decodeURI('a' + lone + '%41') === 'a' + lone + 'A',
                    unescape('%uD800') === lone,
                    unescape('%uDC00') === low].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true,true");
        Ok(())
    }

    /// ECMA-262 §19.2.6.1.2 step 6.c: a lone surrogate has no UTF-8 encoding.
    #[test]
    fn uri_encoders_reject_unpaired_surrogates() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm
            .eval(
                r"function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof URIError; } }
                   var lone = String.fromCharCode(0xD800), low = String.fromCharCode(0xDC00);
                   [throws(() => encodeURI(lone)),
                    throws(() => encodeURI(low)),
                    throws(() => encodeURIComponent(lone + 'A')),
                    throws(() => encodeURIComponent('A' + low)),
                    encodeURI(lone + low) === '%F0%90%80%80'].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true,true");
        Ok(())
    }

    #[test]
    fn uri_codecs_round_trip_astral_code_points() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm
            .eval(
                r"function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof URIError; } }
                   var astral = '\u{1F600}';
                   [encodeURIComponent(astral) === '%F0%9F%98%80',
                    decodeURIComponent(encodeURIComponent(astral)) === astral,
                    encodeURI(astral) === '%F0%9F%98%80',
                    decodeURI('%F0%9F%98%80') === astral,
                    throws(() => decodeURI('%')),
                    throws(() => decodeURIComponent('%G0')),
                    throws(() => decodeURI('%ED%A0%80')),
                    throws(() => decodeURIComponent('%F4%90%80%80')),
                    decodeURI('%3B') === '%3B',
                    decodeURIComponent('%3B') === ';'].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true,true,true,true,true,true,true");
        Ok(())
    }

    #[test]
    fn is_well_formed_reads_utf16_code_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        // A lone surrogate is a code-unit fact, not a scalar one: reading the
        // lossy display text would report every such string as well-formed.
        let value = realm
            .eval(
                r"var lead = '\uD83D', trail = '\uDCA9';
                   [('a' + lead + 'c').isWellFormed(),
                    (lead + trail).isWellFormed(),
                    ('a' + trail + 'c').isWellFormed(),
                    (trail + lead).isWellFormed(),
                    (lead + trail).toWellFormed() === lead + trail,
                    ('a' + lead).toWellFormed().charCodeAt(1) === 0xFFFD].join(',')",
            )?
            .value;
        assert_eq!(value, "false,true,false,false,true,true");
        Ok(())
    }

    #[test]
    fn string_pad_preserves_lone_surrogate_units() -> Result<(), VmError> {
        let mut realm = realm()?;
        // The pad string is truncated by code units, so cutting a surrogate
        // pair leaves the leading unit intact instead of a replacement scalar.
        let value = realm
            .eval(
                r"var poo = '\uD83D\uDCA9';
                   var lead = '\uD83D';
                   var front = 'abc'.padStart(6, poo);
                   var back = 'abc'.padEnd(6, poo);
                   var single = 'a'.padEnd(3, lead);
                   [front.length,
                    front.charCodeAt(0) === 0xD83D,
                    front.charCodeAt(1) === 0xDCA9,
                    front.charCodeAt(2) === 0xD83D,
                    front.slice(3) === 'abc',
                    back.length,
                    back.charCodeAt(3) === 0xD83D,
                    back.charCodeAt(4) === 0xDCA9,
                    back.charCodeAt(5) === 0xD83D,
                    single.charCodeAt(1) === 0xD83D,
                    single.charCodeAt(2) === 0xD83D].join(',')",
            )?
            .value;
        assert_eq!(value, "6,true,true,true,true,6,true,true,true,true,true");
        Ok(())
    }

    #[test]
    fn string_iterator_coerces_this_before_creating_the_iterator() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = realm
            .eval(
                r"var propagated = false, nullish = false;
                   try {
                     String.prototype[Symbol.iterator].call({ toString: function() { throw new RangeError('x'); } });
                   } catch (e) { propagated = e instanceof RangeError; }
                   try { String.prototype[Symbol.iterator].call(null); }
                   catch (e) { nullish = e instanceof TypeError; }
                   var step = String.prototype[Symbol.iterator].call(123).next();
                   [propagated, nullish, step.value === '1', step.done === false].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true");
        Ok(())
    }

    #[test]
    fn throw_type_error_is_one_frozen_intrinsic_per_realm() -> Result<(), VmError> {
        let mut realm = realm()?;
        // One function object backs both restricted Function.prototype
        // properties and every unmapped arguments `callee`, its name is the
        // anonymous non-configurable empty string, and it is non-extensible.
        let value = realm
            .eval(
                r"var strictArgs = (function() { 'use strict'; return arguments; })();
                   var thrower = Object.getOwnPropertyDescriptor(strictArgs, 'callee').get;
                   var callerDesc = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
                   var nonSimple = Object.getOwnPropertyDescriptor(
                     (function(a = 0) { return arguments; })(), 'callee').get;
                   var nameDesc = Object.getOwnPropertyDescriptor(thrower, 'name');
                   var deleted = delete thrower.name;
                   [thrower === callerDesc.get,
                    thrower === callerDesc.set,
                    thrower === nonSimple,
                    nameDesc.value === '',
                    nameDesc.writable === false,
                    nameDesc.enumerable === false,
                    nameDesc.configurable === false,
                    deleted === false,
                    Object.isExtensible(thrower) === false].join(',')",
            )?
            .value;
        assert_eq!(value, "true,true,true,true,true,true,true,true,true");
        Ok(())
    }

    #[test]
    fn throw_type_error_is_distinct_and_realm_branded() -> Result<(), VmError> {
        let mut realm = cross_realm()?;
        let value = realm
            .eval(
                r#"var other = $262.createRealm().global;
                   function localArguments() { 'use strict'; return arguments; }
                   var localThrower = Object.getOwnPropertyDescriptor(localArguments(), 'callee').get;
                   var first = Object.getOwnPropertyDescriptor(
                     other.Function('"use strict"; return arguments;')(), 'callee').get;
                   var second = Object.getOwnPropertyDescriptor(
                     other.Function('"use strict"; return arguments;')(), 'callee').get;
                   var localBranded = false, otherBranded = false;
                   try { localThrower(); } catch (e) { localBranded = e instanceof TypeError; }
                   try { first(); } catch (e) { otherBranded = e instanceof other.TypeError; }
                   [localThrower !== first, first === second,
                    localBranded, otherBranded].join(',')"#,
            )?
            .value;
        assert_eq!(value, "true,true,true,true");
        Ok(())
    }

    #[test]
    fn timers_wait_for_the_host_pump_and_keep_order() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var order = [];
             setTimeout(function (tag) { order.push(tag); }, 30, 'third');
             setTimeout(function (tag) { order.push(tag); }, 5, 'first');
             setTimeout(function (tag) { order.push(tag); }, 5, 'second');",
        )?;
        // Nothing runs until the host pumps the clock (WHATWG HTML §8.6.1).
        assert_eq!(eval(&mut realm, "order.length")?, "0");
        assert_eq!(realm.next_timer_deadline()?, Some(5));
        let first = realm.run_due_timers(5)?;
        assert_eq!(first.fired, 2);
        assert!(first.errors.is_empty(), "{:?}", first.errors);
        assert_eq!(eval(&mut realm, "order.join(',')")?, "first,second");
        assert_eq!(realm.next_timer_deadline()?, Some(30));
        let second = realm.run_due_timers(30)?;
        assert_eq!(second.fired, 1);
        assert_eq!(eval(&mut realm, "order.join(',')")?, "first,second,third");
        assert_eq!(realm.next_timer_deadline()?, None);
        Ok(())
    }

    #[test]
    fn timer_callbacks_get_window_this_and_extra_arguments() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var seen = [];
             setTimeout(function (a, b) {
               seen.push(this === globalThis, a, b, arguments.length);
             }, 0, 7, 'x');",
        )?;
        let outcome = realm.run_due_timers(0)?;
        assert_eq!(outcome.fired, 1);
        assert_eq!(eval(&mut realm, "seen.join(',')")?, "true,7,x,2");
        Ok(())
    }

    #[test]
    fn clear_timeout_and_clear_interval_stop_pending_timers() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var hits = 0;
             var cancelled = setTimeout(function () { hits += 100; }, 1);
             clearTimeout(cancelled);
             var ticks = setInterval(function () { hits += 1; }, 2);
             var stopAfter = setTimeout(function () { clearInterval(ticks); }, 7);",
        )?;
        // The cancelled one-shot never runs. The interval repeats at 2, 4, and
        // 6; the 7 ms one-shot then clears it, so nothing fires at 8 or later.
        assert_eq!(realm.run_due_timers(2)?.fired, 1);
        assert_eq!(realm.run_due_timers(4)?.fired, 1);
        assert_eq!(realm.run_due_timers(6)?.fired, 1);
        assert_eq!(eval(&mut realm, "hits")?, "3");
        let stop = realm.run_due_timers(7)?;
        assert_eq!(stop.fired, 1);
        assert_eq!(realm.next_timer_deadline()?, None);
        let after = realm.run_due_timers(100)?;
        assert_eq!(after.fired, 0);
        assert_eq!(eval(&mut realm, "hits")?, "3");
        Ok(())
    }

    #[test]
    fn timers_scheduled_by_a_callback_run_in_the_same_pump() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var chain = [];
             setTimeout(function () {
               chain.push(1);
               setTimeout(function () { chain.push(2); }, 0);
             }, 0);",
        )?;
        let outcome = realm.run_due_timers(0)?;
        assert_eq!(outcome.fired, 2);
        assert_eq!(eval(&mut realm, "chain.join(',')")?, "1,2");
        Ok(())
    }

    /// Spec: WHATWG HTML §8.6.1 step 11 — nested timers with nesting level > 5
    /// clamp timeout < 4 ms to 4 ms so recursive zero-delay timers yield.
    #[test]
    fn nested_zero_delay_timers_clamp_to_4ms_after_nesting_level_5() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var count = 0;
             function step() {
               count += 1;
               if (count < 8) setTimeout(step, 0);
             }
             setTimeout(step, 0);",
        )?;
        // Nesting levels 1..=5 run at t=0; nesting level 6 clamps to t=4 ms.
        let at_zero = realm.run_due_timers(0)?;
        assert_eq!(at_zero.fired, 5);
        assert_eq!(eval(&mut realm, "count")?, "5");
        assert_eq!(realm.next_timer_deadline()?, Some(4));
        // Advancing to t=4 fires level 6 and schedules level 7 at t=8 ms.
        let at_four = realm.run_due_timers(4)?;
        assert_eq!(at_four.fired, 1);
        assert_eq!(eval(&mut realm, "count")?, "6");
        assert_eq!(realm.next_timer_deadline()?, Some(8));
        Ok(())
    }

    #[test]
    fn timer_callback_exceptions_are_data_and_do_not_stop_the_pump() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var after = false;
             setTimeout(function () { throw new TypeError('boom'); }, 0);
             setTimeout(function () { after = true; }, 0);",
        )?;
        let outcome = realm.run_due_timers(0)?;
        assert_eq!(outcome.fired, 2);
        assert_eq!(outcome.errors, vec!["TypeError: boom".to_owned()]);
        assert_eq!(eval(&mut realm, "after")?, "true");
        Ok(())
    }

    #[test]
    fn the_clock_is_monotonic_for_timer_pumps() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var clock = [];
             var id = setInterval(function () { clock.push(1); }, 5);",
        )?;
        assert_eq!(realm.run_due_timers(5)?.fired, 1);
        // A pump behind the last instant is clamped forward, so the interval
        // does not replay the tick it already ran.
        assert_eq!(realm.run_due_timers(0)?.fired, 0);
        assert_eq!(eval(&mut realm, "clock.length")?, "1");
        assert_eq!(eval(&mut realm, "clearInterval(id), clock.length")?, "1");
        Ok(())
    }

    #[test]
    fn pending_timers_survive_a_realm_snapshot() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            "var fired = 0; setTimeout(function () { fired = 1; }, 5);",
        )?;
        let saved = realm.snapshot()?;
        realm.restore(&saved)?;
        assert_eq!(realm.next_timer_deadline()?, Some(5));
        assert_eq!(realm.run_due_timers(5)?.fired, 1);
        assert_eq!(eval(&mut realm, "fired")?, "1");
        Ok(())
    }

    /// A callback runs script, so it can reach a safepoint and move the nursery
    /// underneath the pump. The queue and the record the pump is working on are
    /// native locals, not interpreter-stack values: they must be published as
    /// native roots before any call that can collect, and re-read afterwards.
    #[test]
    fn timer_pump_keeps_its_queue_and_record_across_a_minor_collection() -> Result<(), VmError> {
        // A production-shaped nursery, so the queue allocated by boot is still
        // young when the first callback scavenges it.
        let mut realm = Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 256 * 1024 * 1024,
            nursery_semi_space_bytes: 8 * 1024 * 1024,
            tenure_age: 2,
        })?;
        eval(
            &mut realm,
            "var ticks = 0;
             var id = setInterval(function () {
               ticks++;
               // Dead on the next iteration: enough cells to cross the minor
               // trigger, so the scavenge copies the live queue to the survivor
               // space while the pump still holds the old address.
               for (var i = 0; i < 24000; i += 1) { ({ index: i }); }
             }, 1);",
        )?;
        // Each pump fires one tick and then touches the queue again: the record
        // to reschedule the interval, and the scan of the next pump.
        for now in 1..=2 {
            let outcome = realm.run_due_timers(now)?;
            assert_eq!(outcome.fired, 1, "pump at {now}: {outcome:?}");
            assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        }
        assert_eq!(eval(&mut realm, "ticks")?, "2");
        assert_eq!(eval(&mut realm, "clearInterval(id), ticks")?, "2");
        Ok(())
    }

    /// `ToNumber(delay)` can run a `valueOf` that collects, and the native
    /// argument slice the dispatcher passes is a copy, so the callback and the
    /// extra arguments must be rooted before the conversion.
    #[test]
    fn timer_schedule_keeps_its_handler_across_a_collecting_delay() -> Result<(), VmError> {
        let mut realm = Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 256 * 1024 * 1024,
            nursery_semi_space_bytes: 8 * 1024 * 1024,
            tenure_age: 2,
        })?;
        eval(
            &mut realm,
            "var fired = 0;
             var delay = { valueOf: function () {
               for (var i = 0; i < 24000; i += 1) { ({ index: i }); }
               return 0;
             } };
             setTimeout(function () { fired += 1; }, delay, 'tag');",
        )?;
        let outcome = realm.run_due_timers(0)?;
        assert_eq!(outcome.fired, 1, "{outcome:?}");
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(eval(&mut realm, "fired")?, "1");
        Ok(())
    }

    #[test]
    fn timer_arguments_are_validated_before_any_record_is_stored() -> Result<(), VmError> {
        let mut realm = realm()?;
        let Err(missing) = realm.eval("setTimeout()") else {
            return Err(VmError::Host("setTimeout() accepted no handler".to_owned()));
        };
        assert!(
            missing.to_string().contains("1 argument required"),
            "unexpected error: {missing}"
        );
        assert_eq!(realm.next_timer_deadline()?, None);
        // WHATWG HTML §8.6.2 defines TimerHandler as `(DOMString or Function)`:
        // an object whose ToString throws must reject before storing a timer.
        let Err(not_convertible) = realm.eval(
            "setTimeout({ toString: function () { throw new TypeError('bad handler'); } }, 0)",
        ) else {
            return Err(VmError::Host(
                "a throwing handler stringification was accepted".to_owned(),
            ));
        };
        assert!(
            not_convertible.to_string().contains("bad handler"),
            "unexpected error: {not_convertible}"
        );
        assert_eq!(realm.next_timer_deadline()?, None);
        // A DOMString handler is a valid TimerHandler and schedules a task.
        assert_eq!(eval(&mut realm, "typeof setTimeout('1', 0)")?, "number");
        assert_eq!(realm.next_timer_deadline()?, Some(0));
        assert_eq!(eval(&mut realm, "typeof setTimeout")?, "function");
        assert_eq!(eval(&mut realm, "setTimeout.length")?, "1");
        assert_eq!(eval(&mut realm, "setInterval.length")?, "1");
        Ok(())
    }
}

#[cfg(test)]
mod language_edge_tests_round_two {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    #[test]
    fn eval_var_bindings_are_deletable() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            realm
                .eval(
                    "var initial;
                 (function() { eval('initial = x; delete x; var x;'); }());
                 typeof initial"
                )?
                .value,
            "undefined"
        );
        assert_eq!(
            realm
                .eval(
                    "var kept;
                 (function() { eval('kept = f; delete f; function f() {}'); }());
                 typeof kept"
                )?
                .value,
            "function"
        );
        // Deleting the eval-created binding makes later resolution fail.
        assert_eq!(
            realm.eval(
                "var gone = false;
                 (function() {
                   eval('var z; delete z; try { z; } catch (e) { gone = e instanceof ReferenceError; }');
                 }());
                 gone"
            )?
            .value,
            "true"
        );
        // Ordinary function locals are not deletable.
        assert_eq!(
            realm
                .eval(
                    "var local;
                 (function() { var w = 1; local = delete w; return w; }());
                 local"
                )?
                .value,
            "false"
        );
        Ok(())
    }

    #[test]
    fn destructuring_resolves_the_target_before_the_property_read() -> Result<(), VmError> {
        let mut realm = realm()?;
        // `SingleNameBinding` resolves the binding, then GetV, then the
        // initializer — observable through a `with` proxy (ECMA-262 §14.3.3.7).
        assert_eq!(
            realm.eval(
                "var log = [];
                 var key = { toString: function() { log.push('key'); return 'p'; } };
                 var source = { get p() { log.push('get'); } };
                 var zero = 0;
                 var env = new Proxy({}, { has: function(t, pk) { log.push('has:' + pk); return false; } });
                 var target;
                 with (env) { var { [key]: target = zero } = source; }
                 var first = log.indexOf('has:target');
                 var read = log.indexOf('get');
                 (first >= 0 && first < read
                   && log.filter(function(entry) { return entry === 'has:target'; }).length === 1
                   && log[log.length - 1] === 'has:zero')"
            )?
            .value,
            "true"
        );
        Ok(())
    }

    #[test]
    fn strict_assignment_keeps_the_unresolvable_reference() -> Result<(), VmError> {
        let mut realm = realm()?;
        // The reference is unresolvable when the left-hand side evaluates, so
        // PutValue throws even though the right-hand side creates the global
        // property first (ECMA-262 §6.2.5.6 step 2).
        assert_eq!(
            realm
                .eval(
                    "'use strict';
                 var threw = false;
                 try { undeclaredTarget = (globalThis.undeclaredTarget = 5); }
                 catch (e) { threw = e instanceof ReferenceError; }
                 threw + ',' + globalThis.undeclaredTarget"
                )?
                .value,
            "true,5"
        );
        Ok(())
    }
}

#[cfg(test)]
mod regexp_duplicate_named_group_tests {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    #[test]
    fn groups_object_collapses_duplicate_names_in_source_order() -> Result<(), VmError> {
        // ECMA-262 §22.2.7.1: a name shared by duplicate groups keeps a single
        // property, in first-occurrence order, holding the value of the
        // capture that participated (the duplicate-named-groups proposal).
        let mut realm = realm()?;
        assert_eq!(
            realm
                .eval(
                    "var three = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/.exec('abc');
                     var two = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/.exec('ad');
                     [three.groups.x, three.groups.y, three.groups.z,
                      Object.keys(three.groups).join('/'),
                      two.groups.x, String(two.groups.y), two.groups.z,
                      Object.keys(two.groups).join('/')].join('|')"
                )?
                .value,
            "b|a|c|x/y/z|a|undefined|d|x/y/z"
        );
        Ok(())
    }

    #[test]
    fn indices_groups_collapse_duplicate_names() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            realm
                .eval(
                    "var m = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/d.exec('abc');
                     var n = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/d.exec('ad');
                     [m.indices.groups.x.join(), m.indices.groups.y.join(),
                      m.indices.groups.z.join(), Object.keys(m.indices.groups).join('/'),
                      n.indices.groups.x.join(), String(n.indices.groups.y),
                      n.indices.groups.z.join()].join('|')"
                )?
                .value,
            "1,2|0,1|2,3|x/y/z|0,1|undefined|1,2"
        );
        Ok(())
    }

    #[test]
    fn replacement_reads_the_participating_duplicate_capture() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(
            realm
                .eval(
                    "'ab'.replace(/(?<x>a)|(?<x>b)/, '[$<x>][$1][$2]') + '|' +
                     'ba'.replace(/(?<x>a)|(?<x>b)/, '[$<x>][$1][$2]') + '|' +
                     'abxab'.replaceAll(/(?<x>a)|(?<x>b)/g, '[$<x>]')"
                )?
                .value,
            "[a][a][]b|[b][][b]a|[a][b]x[a][b]"
        );
        Ok(())
    }
}

#[cfg(test)]
mod dom_tests {
    use super::{
        AttributeName, AttributeValue, DomHost, DomHostError, HostMouseEvent, Realm, VmError,
        test_config,
    };

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// Minimal host used to test the VM's DOM boundary without `ae-dom`.
    #[derive(Debug)]
    struct TestNode {
        kind: u16,
        name: String,
        /// Element namespace URI; `None` is the null namespace.
        namespace: Option<String>,
        /// Element namespace prefix.
        prefix: Option<String>,
        text: String,
        public_id: String,
        system_id: String,
        attrs: Vec<TestAttr>,
        parent: Option<u64>,
        children: Vec<u64>,
    }

    /// One attribute of the test host, keyed by `(namespace, local_name)`.
    #[derive(Debug, Clone)]
    struct TestAttr {
        name: String,
        local_name: String,
        namespace: Option<String>,
        prefix: Option<String>,
        value: String,
    }

    impl TestNode {
        /// Qualified name for an element, or the stored name for other kinds.
        fn qualified_name(&self) -> String {
            match &self.prefix {
                Some(prefix) => format!("{prefix}:{}", self.name),
                None => self.name.clone(),
            }
        }
    }

    #[derive(Debug)]
    pub(super) struct TestDom {
        nodes: Vec<TestNode>,
        ranges: Vec<TestRangeSlot>,
        layout_rev: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
        metrics_calls: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    }

    /// One live range in the test host: two boundary points, `(node, offset)`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct TestRange {
        start: (u64, u32),
        end: (u64, u32),
    }

    /// A generational slot for a live range, mirroring `ae-dom`'s registry so a
    /// released handle can never alias a later range.
    #[derive(Debug, Clone, Copy)]
    struct TestRangeSlot {
        generation: u32,
        range: Option<TestRange>,
    }

    impl TestDom {
        pub(super) fn new() -> Self {
            Self {
                nodes: vec![TestNode {
                    kind: 9,
                    name: "#document".to_owned(),
                    namespace: None,
                    prefix: None,
                    text: String::new(),
                    public_id: String::new(),
                    system_id: String::new(),
                    attrs: Vec::new(),
                    parent: None,
                    children: Vec::new(),
                }],
                ranges: Vec::new(),
                layout_rev: None,
                metrics_calls: None,
            }
        }

        fn allocate(&mut self, node: TestNode) -> u64 {
            let handle = u64::try_from(self.nodes.len()).unwrap_or(u64::MAX);
            self.nodes.push(node);
            handle
        }

        fn element(&mut self, name: &str) -> u64 {
            let name = name.to_ascii_lowercase();
            self.allocate(TestNode {
                kind: 1,
                name,
                namespace: Some(Self::TEST_HTML_NAMESPACE.to_owned()),
                prefix: None,
                text: String::new(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            })
        }

        /// Detaches `node` from its parent, if any.
        fn detach(&mut self, node: u64) {
            if let Some(index) = self.node_index(node)
                && let Some(parent) = self.nodes[index].parent
                && let Some(parent_index) = self.node_index(parent)
            {
                self.nodes[parent_index]
                    .children
                    .retain(|child| *child != node);
                self.nodes[index].parent = None;
            }
        }

        fn clone_into(&mut self, node: u64, deep: bool) -> Result<u64, DomHostError> {
            let index = self.any(node)?;
            let source = &self.nodes[index];
            if source.kind == 9 {
                return Err(DomHostError::NotSupported(
                    "a document cannot be cloned".to_owned(),
                ));
            }
            let clone = self.allocate(TestNode {
                kind: source.kind,
                name: source.name.clone(),
                namespace: source.namespace.clone(),
                prefix: source.prefix.clone(),
                text: source.text.clone(),
                public_id: source.public_id.clone(),
                system_id: source.system_id.clone(),
                attrs: source.attrs.clone(),
                parent: None,
                children: Vec::new(),
            });
            if deep {
                let children = self.nodes[index].children.clone();
                for child in children {
                    let child_clone = self.clone_into(child, true)?;
                    self.link(clone, child_clone);
                }
            }
            Ok(clone)
        }

        pub(super) fn add_skeleton(&mut self) -> u64 {
            let html = self.element("html");
            let body = self.element("body");
            self.link(0, html);
            self.link(html, body);
            body
        }

        fn link(&mut self, parent: u64, child: u64) {
            if let (Some(parent_index), Some(child_index)) =
                (self.node_index(parent), self.node_index(child))
            {
                self.nodes[parent_index].children.push(child);
                self.nodes[child_index].parent = Some(parent);
            }
        }

        fn node_index(&self, handle: u64) -> Option<usize> {
            usize::try_from(handle)
                .ok()
                .filter(|index| *index < self.nodes.len())
        }

        fn any(&self, handle: u64) -> Result<usize, DomHostError> {
            self.node_index(handle)
                .ok_or_else(|| DomHostError::NotFound("stale handle".to_owned()))
        }

        fn text_of(&self, handle: u64) -> String {
            let Some(index) = self.node_index(handle) else {
                return String::new();
            };
            let node = &self.nodes[index];
            if node.kind == 3 || node.kind == 8 {
                return node.text.clone();
            }
            let mut text = String::new();
            for child in &node.children {
                text.push_str(&self.text_of(*child));
            }
            text
        }

        /// The HTML namespace URI, which is the only namespace this test host
        /// models. Real SVG/MathML trees live in `ae-dom`.
        const TEST_HTML_NAMESPACE: &'static str = "http://www.w3.org/1999/xhtml";

        fn require_element(&self, handle: u64) -> Result<usize, DomHostError> {
            let index = self.any(handle)?;
            if self.nodes[index].kind != 1 {
                return Err(DomHostError::TypeMismatch(
                    "node is not an element".to_owned(),
                ));
            }
            Ok(index)
        }

        /// The DOM "valid attribute local name" test, approximated: no empty
        /// name, no ASCII whitespace, and none of `"'><=/`.
        fn check_attribute_name(name: &str) -> Result<(), DomHostError> {
            let invalid = name.is_empty()
                || name.chars().any(|ch| {
                    ch.is_ascii_whitespace() || ch.is_control() || "\"'><=/".contains(ch)
                });
            if invalid {
                return Err(DomHostError::InvalidCharacter(
                    "the name is not a valid attribute name".to_owned(),
                ));
            }
            Ok(())
        }

        /// The DOM "validate and extract" step, test-only: splitting at the
        /// first colon, the local-name production, and the namespace
        /// constraints of WHATWG DOM §1.4.
        fn namespace_parts(
            namespace: Option<&str>,
            qualified_name: &str,
            attribute: bool,
        ) -> Result<(Option<String>, Option<String>, String), DomHostError> {
            const XML: &str = "http://www.w3.org/XML/1998/namespace";
            const XMLNS: &str = "http://www.w3.org/2000/xmlns/";
            let namespace = namespace
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let (prefix, local_name) = match qualified_name.find(':') {
                Some(position) => {
                    let prefix = &qualified_name[..position];
                    let invalid = prefix.is_empty()
                        || prefix
                            .chars()
                            .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '>'));
                    if invalid {
                        return Err(DomHostError::InvalidCharacter(
                            "the namespace prefix is not valid".to_owned(),
                        ));
                    }
                    (Some(prefix.to_owned()), &qualified_name[position + 1..])
                }
                None => (None, qualified_name),
            };
            let valid = if attribute {
                !local_name.is_empty()
                    && !local_name
                        .chars()
                        .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '=' | '>'))
            } else {
                let mut chars = local_name.chars();
                match chars.next() {
                    None => false,
                    Some(first) if first.is_ascii_alphabetic() => !local_name
                        .chars()
                        .any(|ch| ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '>')),
                    Some(first) if matches!(first, ':' | '_') || (first as u32) >= 0x80 => chars
                        .all(|ch| {
                            ch.is_ascii_alphanumeric()
                                || matches!(ch, '-' | '.' | ':' | '_')
                                || (ch as u32) >= 0x80
                        }),
                    Some(_) => false,
                }
            };
            if !valid {
                return Err(DomHostError::InvalidCharacter(
                    "the local name is not valid".to_owned(),
                ));
            }
            if prefix.is_some() && namespace.is_none() {
                return Err(DomHostError::Namespace(
                    "a prefix requires a namespace".to_owned(),
                ));
            }
            if prefix.as_deref() == Some("xml") && namespace.as_deref() != Some(XML) {
                return Err(DomHostError::Namespace(
                    "the xml prefix requires the XML namespace".to_owned(),
                ));
            }
            if (qualified_name == "xmlns" || prefix.as_deref() == Some("xmlns"))
                && namespace.as_deref() != Some(XMLNS)
            {
                return Err(DomHostError::Namespace(
                    "xmlns requires the XMLNS namespace".to_owned(),
                ));
            }
            if namespace.as_deref() == Some(XMLNS)
                && qualified_name != "xmlns"
                && prefix.as_deref() != Some("xmlns")
            {
                return Err(DomHostError::Namespace(
                    "the XMLNS namespace only accepts xmlns names".to_owned(),
                ));
            }
            Ok((namespace, prefix, local_name.to_owned()))
        }

        /// Serializes nodes as HTML. Test-only: it is not a conforming
        /// serializer, just enough for the VM boundary tests. `ae-dom` owns the
        /// real `WHATWG HTML §13.3` implementation.
        fn serialize_nodes(&self, nodes: &[u64], out: &mut String) {
            for node in nodes {
                let Some(index) = self.node_index(*node) else {
                    continue;
                };
                let entry = &self.nodes[index];
                match entry.kind {
                    1 => {
                        let tag = entry.qualified_name();
                        out.push('<');
                        out.push_str(&tag);
                        for attribute in &entry.attrs {
                            out.push(' ');
                            out.push_str(&attribute.name);
                            out.push_str("=\"");
                            Self::escape_into(&attribute.value, '"', out);
                            out.push('"');
                        }
                        out.push('>');
                        self.serialize_nodes(&entry.children, out);
                        out.push_str("</");
                        out.push_str(&tag);
                        out.push('>');
                    }
                    3 => Self::escape_into(&entry.text, '\0', out),
                    8 => {
                        out.push_str("<!--");
                        out.push_str(&entry.text);
                        out.push_str("-->");
                    }
                    _ => self.serialize_nodes(&entry.children, out),
                }
            }
        }

        fn escape_into(text: &str, quote: char, out: &mut String) {
            for ch in text.chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' if quote == '"' => out.push_str("&quot;"),
                    '\'' if quote == '\'' => out.push_str("&#39;"),
                    _ => out.push(ch),
                }
            }
        }

        /// Parses `<tag attr="value">`, `</tag>`, and text. Test-only fragment
        /// parsing: not conforming, not tolerant, no foreign content.
        fn parse_fragment(&mut self, html: &str) -> Result<Vec<u64>, DomHostError> {
            let mut roots = Vec::new();
            let mut stack: Vec<u64> = Vec::new();
            let mut rest = html;
            while let Some(open) = rest.find('<') {
                if open > 0 {
                    let node = self.create_text(&rest[..open])?;
                    self.attach(&mut roots, &stack, node);
                }
                rest = &rest[open..];
                let Some(close) = rest.find('>') else {
                    break;
                };
                let token = rest[1..close].to_owned();
                rest = &rest[close + 1..];
                if let Some(name) = token.strip_prefix('/') {
                    let name = name.trim();
                    if let Some(position) = stack
                        .iter()
                        .rposition(|node| self.nodes[*node as usize].name == name)
                    {
                        stack.truncate(position);
                    }
                } else {
                    let mut parts = token.split_whitespace();
                    let Some(name) = parts.next() else {
                        continue;
                    };
                    let element = self.element(name);
                    let entry = self.require_element(element)?;
                    for attribute in parts {
                        if let Some((key, value)) = attribute.split_once('=') {
                            let value = value.trim_matches('"').trim_matches('\'');
                            self.nodes[entry].attrs.push(TestAttr {
                                name: key.to_owned(),
                                local_name: key.to_owned(),
                                namespace: None,
                                prefix: None,
                                value: value.to_owned(),
                            });
                        }
                    }
                    self.attach(&mut roots, &stack, element);
                    stack.push(element);
                }
            }
            if !rest.is_empty() {
                let node = self.create_text(rest)?;
                self.attach(&mut roots, &stack, node);
            }
            Ok(roots)
        }

        fn attach(&mut self, roots: &mut Vec<u64>, stack: &[u64], node: u64) {
            match stack.last() {
                Some(parent) => self.link(*parent, node),
                None => roots.push(node),
            }
        }
    }

    /// One compound of the test-only selector subset: tag, `.class`, `#id`,
    /// `[attr]`/`[attr=value]`, and `:scope`, with `>`/descendant combinators.
    ///
    /// Real selector parsing and matching belong to `ae-css`/`ae-style` and are exercised in
    /// the `ae-runtime` adapter; the VM tests only need a host that distinguishes scopes,
    /// orders results, and reports invalid syntax.
    #[derive(Debug, Default)]
    struct Compound {
        tag: Option<String>,
        id: Option<String>,
        classes: Vec<String>,
        attrs: Vec<(String, Option<String>)>,
        scope: bool,
    }

    #[derive(Debug)]
    struct Part {
        child: bool,
        compound: Compound,
    }

    fn selector_ident(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
        let mut ident = String::new();
        while let Some(ch) = chars.peek() {
            if ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_' {
                ident.push(*ch);
                chars.next();
            } else {
                break;
            }
        }
        (!ident.is_empty()).then_some(ident)
    }

    fn flush_part(
        parts: &mut Vec<Part>,
        compound: &mut Compound,
        fresh: &mut bool,
        pending_child: &mut bool,
    ) {
        if *fresh {
            parts.push(Part {
                child: *pending_child,
                compound: std::mem::take(compound),
            });
            *fresh = false;
            *pending_child = false;
        }
    }

    fn parse_selector(text: &str) -> Option<Vec<Part>> {
        let mut parts: Vec<Part> = Vec::new();
        let mut compound = Compound::default();
        let mut fresh = false;
        let mut pending_child = false;
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '>' => {
                    flush_part(&mut parts, &mut compound, &mut fresh, &mut pending_child);
                    if parts.is_empty() {
                        return None;
                    }
                    pending_child = true;
                }
                ch if ch.is_ascii_whitespace() => {
                    flush_part(&mut parts, &mut compound, &mut fresh, &mut pending_child);
                }
                '*' => fresh = true,
                '.' => {
                    compound.classes.push(selector_ident(&mut chars)?);
                    fresh = true;
                }
                '#' => {
                    compound.id = Some(selector_ident(&mut chars)?);
                    fresh = true;
                }
                ':' => {
                    if selector_ident(&mut chars)? != "scope" {
                        return None;
                    }
                    compound.scope = true;
                    fresh = true;
                }
                '[' => {
                    let mut body = String::new();
                    loop {
                        match chars.next()? {
                            ']' => break,
                            other => body.push(other),
                        }
                    }
                    let (name, value) = match body.split_once('=') {
                        Some((name, value)) => (
                            name.trim().to_owned(),
                            Some(value.trim().trim_matches(['"', '\'']).to_owned()),
                        ),
                        None => (body.trim().to_owned(), None),
                    };
                    if name.is_empty() {
                        return None;
                    }
                    compound.attrs.push((name, value));
                    fresh = true;
                }
                ch if ch.is_ascii_alphabetic() => {
                    let mut tag = String::from(ch);
                    tag.push_str(&selector_ident(&mut chars).unwrap_or_default());
                    compound.tag = Some(tag);
                    fresh = true;
                }
                _ => return None,
            }
        }
        if fresh {
            parts.push(Part {
                child: pending_child,
                compound,
            });
            pending_child = false;
        }
        if parts.is_empty() || pending_child {
            return None;
        }
        Some(parts)
    }

    impl TestDom {
        fn attr(&self, node: u64, name: &str) -> Option<String> {
            let index = self.node_index(node)?;
            self.nodes[index]
                .attrs
                .iter()
                .find(|attr| attr.name == name)
                .map(|attr| attr.value.clone())
        }

        fn parent_element_of(&self, node: u64) -> Option<u64> {
            let parent = self
                .nodes
                .get(usize::try_from(node).ok()?)
                .and_then(|n| n.parent)?;
            let index = self.node_index(parent)?;
            (self.nodes[index].kind == 1).then_some(parent)
        }

        /// Descendant elements in document order, excluding `scope` itself.
        fn descendant_elements_of(&self, scope: u64) -> Vec<u64> {
            let Some(index) = self.node_index(scope) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut stack: Vec<u64> = self.nodes[index].children.clone();
            stack.reverse();
            while let Some(node) = stack.pop() {
                let Some(index) = self.node_index(node) else {
                    continue;
                };
                if self.nodes[index].kind == 1 {
                    out.push(node);
                }
                for child in self.nodes[index].children.iter().rev() {
                    stack.push(*child);
                }
            }
            out
        }

        fn compound_matches(&self, compound: &Compound, node: u64, scope: Option<u64>) -> bool {
            let Some(index) = self.node_index(node) else {
                return false;
            };
            if self.nodes[index].kind != 1 {
                return false;
            }
            if let Some(tag) = &compound.tag
                && !self.nodes[index].name.eq_ignore_ascii_case(tag)
            {
                return false;
            }
            if compound.scope && scope != Some(node) {
                return false;
            }
            if let Some(id) = &compound.id
                && self.attr(node, "id").as_deref() != Some(id.as_str())
            {
                return false;
            }
            for class in &compound.classes {
                let has = self.attr(node, "class").is_some_and(|classes| {
                    classes.split_ascii_whitespace().any(|token| token == class)
                });
                if !has {
                    return false;
                }
            }
            for (name, value) in &compound.attrs {
                let Some(actual) = self.attr(node, name) else {
                    return false;
                };
                if value.as_ref().is_some_and(|value| actual != *value) {
                    return false;
                }
            }
            true
        }

        fn part_matches(
            &self,
            parts: &[Part],
            index: usize,
            node: u64,
            scope: Option<u64>,
        ) -> bool {
            if !self.compound_matches(&parts[index].compound, node, scope) {
                return false;
            }
            if index == 0 {
                return true;
            }
            if parts[index].child {
                return self
                    .parent_element_of(node)
                    .is_some_and(|parent| self.part_matches(parts, index - 1, parent, scope));
            }
            let mut ancestor = self.parent_element_of(node);
            while let Some(current) = ancestor {
                if self.part_matches(parts, index - 1, current, scope) {
                    return true;
                }
                ancestor = self.parent_element_of(current);
            }
            false
        }

        fn select(&self, scope: u64, selector: &str) -> Result<Vec<u64>, DomHostError> {
            let parts = parse_selector(selector).ok_or_else(|| {
                DomHostError::Syntax(format!("invalid test selector: {selector}"))
            })?;
            let bound = self
                .node_index(scope)
                .filter(|index| self.nodes[*index].kind == 1)
                .map(|_| scope);
            Ok(self
                .descendant_elements_of(scope)
                .into_iter()
                .filter(|node| self.part_matches(&parts, parts.len() - 1, *node, bound))
                .collect())
        }

        fn matches_in_scope(&self, element: u64, selector: &str) -> Result<bool, DomHostError> {
            let parts = parse_selector(selector).ok_or_else(|| {
                DomHostError::Syntax(format!("invalid test selector: {selector}"))
            })?;
            Ok(self.part_matches(&parts, parts.len() - 1, element, Some(element)))
        }
    }

    /// The test host's live-range and boundary-point engine.
    ///
    /// Spec: WHATWG DOM §5.2 (boundary points), §5.6 (live ranges and the
    /// `Range` algorithms), and §5.7 (`StaticRange`). `TestDom` keeps the same
    /// value semantics as `ae-dom` over its flat node vector; the complete,
    /// optimized algorithms stay in `ae-dom`, and `RuntimeDomHost` exercises
    /// them end to end. This engine exists so the VM's wrapper surface can be
    /// unit-tested against a real tree without depending on `ae-dom`.
    impl TestDom {
        fn stale_range() -> DomHostError {
            DomHostError::NotFound("stale range handle".to_owned())
        }

        fn too_large() -> DomHostError {
            DomHostError::Host("test tree is too large".to_owned())
        }

        fn range_slot(&self, handle: u64) -> Result<usize, DomHostError> {
            let index =
                usize::try_from(handle & u64::from(u32::MAX)).map_err(|_| Self::stale_range())?;
            let generation = u32::try_from(handle >> 32).map_err(|_| Self::stale_range())?;
            let slot = self.ranges.get(index).ok_or_else(Self::stale_range)?;
            if slot.generation != generation || slot.range.is_none() {
                return Err(Self::stale_range());
            }
            Ok(index)
        }

        fn range(&self, handle: u64) -> Result<TestRange, DomHostError> {
            let index = self.range_slot(handle)?;
            self.ranges[index].range.ok_or_else(Self::stale_range)
        }

        fn store_range(&mut self, handle: u64, range: TestRange) -> Result<(), DomHostError> {
            let index = self.range_slot(handle)?;
            self.ranges[index].range = Some(range);
            Ok(())
        }

        fn add_range(&mut self, range: TestRange) -> Result<u64, DomHostError> {
            let free = self
                .ranges
                .iter()
                .position(|slot| slot.range.is_none() && slot.generation != 0);
            let index = match free {
                Some(index) => index,
                None => {
                    self.ranges.push(TestRangeSlot {
                        generation: 1,
                        range: None,
                    });
                    self.ranges
                        .len()
                        .checked_sub(1)
                        .ok_or_else(Self::too_large)?
                }
            };
            let slot = self.ranges[index];
            self.ranges[index].range = Some(range);
            Ok((u64::from(slot.generation) << 32)
                | u64::try_from(index).map_err(|_| Self::too_large())?)
        }

        fn release_range(&mut self, handle: u64) -> Result<(), DomHostError> {
            let index = self.range_slot(handle)?;
            self.ranges[index].range = None;
            self.ranges[index].generation =
                self.ranges[index].generation.checked_add(1).unwrap_or(0);
            Ok(())
        }

        fn node_kind(&self, node: u64) -> Result<u16, DomHostError> {
            let index = self.any(node)?;
            Ok(self.nodes[index].kind)
        }

        fn is_char_data(&self, node: u64) -> Result<bool, DomHostError> {
            Ok(matches!(self.node_kind(node)?, 3 | 8))
        }

        fn utf16_len(text: &str) -> u32 {
            u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX)
        }

        fn utf16_units(text: &str) -> Vec<u16> {
            text.encode_utf16().collect()
        }

        fn utf16_slice(text: &str, start: u32, end: u32) -> String {
            let units = Self::utf16_units(text);
            let start = usize::try_from(start)
                .unwrap_or(units.len())
                .min(units.len());
            let end = usize::try_from(end).unwrap_or(units.len()).min(units.len());
            String::from_utf16_lossy(&units[start..end.max(start)])
        }

        fn node_len(&self, node: u64) -> Result<u32, DomHostError> {
            let index = self.any(node)?;
            let node = &self.nodes[index];
            match node.kind {
                10 => Ok(0),
                3 | 8 => Ok(Self::utf16_len(&node.text)),
                _ => u32::try_from(node.children.len()).map_err(|_| Self::too_large()),
            }
        }

        fn child_list(&self, node: u64) -> Result<Vec<u64>, DomHostError> {
            Ok(self.nodes[self.any(node)?].children.clone())
        }

        fn parent_of(&self, node: u64) -> Result<Option<u64>, DomHostError> {
            Ok(self.nodes[self.any(node)?].parent)
        }

        fn child_index(&self, parent: u64, child: u64) -> Result<u32, DomHostError> {
            let children = self.child_list(parent)?;
            let position = children
                .iter()
                .position(|candidate| *candidate == child)
                .ok_or_else(|| DomHostError::InvalidNodeType("node has no parent".to_owned()))?;
            u32::try_from(position).map_err(|_| Self::too_large())
        }

        fn tree_root(&self, node: u64) -> Result<u64, DomHostError> {
            let limit = self.nodes.len().saturating_add(1);
            let mut current = node;
            for _ in 0..limit {
                match self.parent_of(current)? {
                    Some(parent) => current = parent,
                    None => return Ok(current),
                }
            }
            Err(DomHostError::Host("tree contains a cycle".to_owned()))
        }

        /// Whether `ancestor` is an inclusive ancestor of `node`.
        fn includes(&self, ancestor: u64, node: u64) -> Result<bool, DomHostError> {
            let limit = self.nodes.len().saturating_add(1);
            let mut current = node;
            for _ in 0..limit {
                if current == ancestor {
                    return Ok(true);
                }
                match self.parent_of(current)? {
                    Some(parent) => current = parent,
                    None => return Ok(false),
                }
            }
            Err(DomHostError::Host("tree contains a cycle".to_owned()))
        }

        /// The child of `ancestor` on the path to `descendant`, if any.
        fn child_under(&self, ancestor: u64, descendant: u64) -> Result<Option<u64>, DomHostError> {
            let limit = self.nodes.len().saturating_add(1);
            let mut current = descendant;
            for _ in 0..limit {
                match self.parent_of(current)? {
                    Some(parent) if parent == ancestor => return Ok(Some(current)),
                    Some(parent) => current = parent,
                    None => return Ok(None),
                }
            }
            Err(DomHostError::Host("tree contains a cycle".to_owned()))
        }

        fn preorder(&self, root: u64) -> Result<Vec<u64>, DomHostError> {
            let mut ordered = Vec::new();
            let mut stack = vec![root];
            let limit = self.nodes.len().saturating_add(1);
            while let Some(node) = stack.pop() {
                if ordered.len() > limit || ordered.contains(&node) {
                    continue;
                }
                ordered.push(node);
                let mut children = self.child_list(node)?;
                children.reverse();
                stack.extend(children);
            }
            Ok(ordered)
        }

        /// Spec: WHATWG DOM §5.2, "position of a boundary point". The caller
        /// has already established that both nodes share one tree.
        fn compare_points(
            &self,
            a: (u64, u32),
            b: (u64, u32),
        ) -> Result<std::cmp::Ordering, DomHostError> {
            use std::cmp::Ordering;
            if a.0 == b.0 {
                return Ok(a.1.cmp(&b.1));
            }
            let order = self.preorder(self.tree_root(a.0)?)?;
            let a_position = order.iter().position(|node| *node == a.0);
            let b_position = order.iter().position(|node| *node == b.0);
            let (Some(a_position), Some(b_position)) = (a_position, b_position) else {
                return Err(DomHostError::NotFound("stale node".to_owned()));
            };
            if a_position > b_position {
                return Ok(self.compare_points(b, a)?.reverse());
            }
            if let Some(child) = self.child_under(a.0, b.0)? {
                let index = self.child_index(a.0, child)?;
                return Ok(if index < a.1 {
                    Ordering::Greater
                } else {
                    Ordering::Less
                });
            }
            Ok(Ordering::Less)
        }

        fn point_order(
            &self,
            a: (u64, u32),
            b: (u64, u32),
        ) -> Result<std::cmp::Ordering, DomHostError> {
            if self.tree_root(a.0)? != self.tree_root(b.0)? {
                return Err(DomHostError::WrongDocument(
                    "boundary points are in different trees".to_owned(),
                ));
            }
            self.compare_points(a, b)
        }

        fn validate_point(&self, point: (u64, u32)) -> Result<(), DomHostError> {
            if self.node_kind(point.0)? == 10 {
                return Err(DomHostError::InvalidNodeType(
                    "a DocumentType is not a boundary container".to_owned(),
                ));
            }
            if point.1 > self.node_len(point.0)? {
                return Err(DomHostError::IndexSize(
                    "offset is past the node's length".to_owned(),
                ));
            }
            Ok(())
        }

        fn sibling_point(&self, node: u64, delta: u32) -> Result<(u64, u32), DomHostError> {
            let parent = self
                .parent_of(node)?
                .ok_or_else(|| DomHostError::InvalidNodeType("node has no parent".to_owned()))?;
            let index = self
                .child_index(parent, node)?
                .checked_add(delta)
                .ok_or_else(Self::too_large)?;
            Ok((parent, index))
        }

        fn set_range_start(&mut self, handle: u64, point: (u64, u32)) -> Result<(), DomHostError> {
            use std::cmp::Ordering;
            self.validate_point(point)?;
            let range = self.range(handle)?;
            let keeps_end = self.tree_root(range.start.0)? == self.tree_root(point.0)?
                && self.point_order(point, range.end)? != Ordering::Greater;
            let updated = if keeps_end {
                TestRange {
                    start: point,
                    end: range.end,
                }
            } else {
                TestRange {
                    start: point,
                    end: point,
                }
            };
            self.store_range(handle, updated)
        }

        fn set_range_end(&mut self, handle: u64, point: (u64, u32)) -> Result<(), DomHostError> {
            use std::cmp::Ordering;
            self.validate_point(point)?;
            let range = self.range(handle)?;
            let keeps_start = self.tree_root(range.end.0)? == self.tree_root(point.0)?
                && self.point_order(point, range.start)? != Ordering::Less;
            let updated = if keeps_start {
                TestRange {
                    start: range.start,
                    end: point,
                }
            } else {
                TestRange {
                    start: point,
                    end: point,
                }
            };
            self.store_range(handle, updated)
        }

        fn common_ancestor(&self, start: (u64, u32), end: (u64, u32)) -> Result<u64, DomHostError> {
            let limit = self.nodes.len().saturating_add(1);
            let mut container = start.0;
            for _ in 0..limit {
                if self.includes(container, end.0)? {
                    return Ok(container);
                }
                container = self
                    .parent_of(container)?
                    .ok_or_else(|| DomHostError::NotFound("boundary is stale".to_owned()))?;
            }
            Err(DomHostError::Host("tree contains a cycle".to_owned()))
        }

        fn partial_child(
            &self,
            common: u64,
            from: u64,
            other: u64,
        ) -> Result<Option<u64>, DomHostError> {
            if from == common {
                return Ok(None);
            }
            let Some(child) = self.child_under(common, from)? else {
                return Ok(None);
            };
            if self.includes(child, other)? {
                return Ok(None);
            }
            Ok(Some(child))
        }

        fn contained_children(
            &self,
            common: u64,
            start: (u64, u32),
            end: (u64, u32),
        ) -> Result<Vec<u64>, DomHostError> {
            use std::cmp::Ordering;
            let mut contained = Vec::new();
            for child in self.child_list(common)? {
                let at_start = (child, 0);
                let at_end = (child, self.node_len(child)?);
                if self.point_order(at_start, start)? == Ordering::Greater
                    && self.point_order(at_end, end)? == Ordering::Less
                {
                    contained.push(child);
                }
            }
            Ok(contained)
        }

        /// Spec: WHATWG DOM §5.6, the point the range collapses to when the
        /// selected content is extracted or deleted.
        fn deletion_caret(
            &self,
            start: (u64, u32),
            end: (u64, u32),
        ) -> Result<(u64, u32), DomHostError> {
            if self.includes(start.0, end.0)? {
                return Ok(start);
            }
            let limit = self.nodes.len().saturating_add(1);
            let mut reference = start.0;
            for _ in 0..limit {
                let Some(parent) = self.parent_of(reference)? else {
                    return Err(DomHostError::NotFound("boundary is stale".to_owned()));
                };
                if self.includes(parent, end.0)? {
                    let index = self
                        .child_index(parent, reference)?
                        .checked_add(1)
                        .ok_or_else(Self::too_large)?;
                    return Ok((parent, index));
                }
                reference = parent;
            }
            Err(DomHostError::Host("tree contains a cycle".to_owned()))
        }

        /// Spec: WHATWG DOM §5.6, the partially contained nodes of a range.
        fn partially_contained(&self, range: TestRange) -> Result<Vec<u64>, DomHostError> {
            if range.start.0 == range.end.0 {
                return Ok(Vec::new());
            }
            let limit = self.nodes.len().saturating_add(1);
            let mut nodes = Vec::new();
            for boundary in [range.start.0, range.end.0] {
                let mut cursor = Some(boundary);
                for _ in 0..limit {
                    let Some(node) = cursor else {
                        break;
                    };
                    let holds_start = self.includes(node, range.start.0)?;
                    let holds_end = self.includes(node, range.end.0)?;
                    if holds_start != holds_end {
                        nodes.push(node);
                    }
                    cursor = self.parent_of(node)?;
                }
            }
            Ok(nodes)
        }

        fn new_node(&mut self, kind: u16, name: &str, text: &str) -> u64 {
            self.allocate(TestNode {
                kind,
                name: name.to_owned(),
                namespace: None,
                prefix: None,
                text: text.to_owned(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            })
        }

        fn new_fragment(&mut self) -> u64 {
            self.new_node(11, "#document-fragment", "")
        }

        fn new_data(&mut self, kind: u16, text: &str) -> u64 {
            if kind == 8 {
                self.new_node(8, "#comment", text)
            } else {
                self.new_node(3, "#text", text)
            }
        }

        fn data(&self, node: u64) -> Result<String, DomHostError> {
            Ok(self.nodes[self.any(node)?].text.clone())
        }

        fn set_data(&mut self, node: u64, text: &str) -> Result<(), DomHostError> {
            let index = self.any(node)?;
            text.clone_into(&mut self.nodes[index].text);
            Ok(())
        }

        /// Spec: WHATWG DOM §4.2.3, replace all.
        fn replace_all_run(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
            for child in self.child_list(parent)? {
                self.remove_child(parent, child)?;
            }
            if let Some(node) = node {
                for child in self.child_list(node)? {
                    self.append_child(parent, child)?;
                }
            }
            Ok(())
        }

        fn replace_data_run(
            &mut self,
            node: u64,
            offset: u32,
            count: u32,
            data: &str,
        ) -> Result<(), DomHostError> {
            let current = self.data(node)?;
            let length = Self::utf16_len(&current);
            if offset > length {
                return Err(DomHostError::IndexSize(
                    "the offset is past the data".to_owned(),
                ));
            }
            let end = offset.saturating_add(count).min(length);
            let head = Self::utf16_slice(&current, 0, offset);
            let tail = Self::utf16_slice(&current, end, length);
            let replaced = format!("{head}{data}{tail}");
            self.set_data(node, &replaced)
        }

        fn clone_subtree(&mut self, node: u64, deep: bool) -> Result<u64, DomHostError> {
            self.clone_into(node, deep)
        }

        /// Spec: WHATWG DOM §5.6, split a `Text` node at `offset`.
        fn split_text_at(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
            let data = self.data(node)?;
            let head = Self::utf16_slice(&data, 0, offset);
            let tail = Self::utf16_slice(&data, offset, Self::utf16_len(&data));
            let created = self.new_data(3, &tail);
            let parent = self
                .parent_of(node)?
                .ok_or_else(|| DomHostError::HierarchyRequest("text has no parent".to_owned()))?;
            let index = self.child_index(parent, node)?;
            self.set_data(node, &head)?;
            let after = index.checked_add(1).ok_or_else(Self::too_large)?;
            let next = self
                .child_list(parent)?
                .get(usize::try_from(after).unwrap_or(usize::MAX))
                .copied();
            self.insert_before(parent, created, next)?;
            Ok(created)
        }

        /// `Text.wholeText` over the test host: this node plus its logically
        /// adjacent `Text` siblings (WHATWG DOM §4.11).
        fn whole_text_run(&mut self, node: u64) -> Result<String, DomHostError> {
            let mut text = String::new();
            let mut before = Vec::new();
            let mut cursor = self.sibling_before(node)?;
            while let Some(current) = cursor {
                if self.nodes[self.any(current)?].kind != 3 {
                    break;
                }
                before.push(current);
                cursor = self.sibling_before(current)?;
            }
            for slot in before.into_iter().rev() {
                text.push_str(&self.data(slot)?);
            }
            text.push_str(&self.data(node)?);
            let mut cursor = self.sibling_after(node)?;
            while let Some(current) = cursor {
                if self.nodes[self.any(current)?].kind != 3 {
                    break;
                }
                text.push_str(&self.data(current)?);
                cursor = self.sibling_after(current)?;
            }
            Ok(text)
        }

        /// The previous sibling of `node`, read from its parent's child list.
        fn sibling_before(&self, node: u64) -> Result<Option<u64>, DomHostError> {
            let Some(parent) = self.parent_of(node)? else {
                return Ok(None);
            };
            let children = self.child_list(parent)?;
            let index = children.iter().position(|candidate| *candidate == node);
            Ok(index
                .and_then(|position| position.checked_sub(1))
                .map(|before| children[before]))
        }

        /// The next sibling of `node`, read from its parent's child list.
        fn sibling_after(&self, node: u64) -> Result<Option<u64>, DomHostError> {
            let Some(parent) = self.parent_of(node)? else {
                return Ok(None);
            };
            let index = self.child_index(parent, node)?;
            let after = index.checked_add(1).ok_or_else(Self::too_large)?;
            Ok(self
                .child_list(parent)?
                .get(usize::try_from(after).unwrap_or(usize::MAX))
                .copied())
        }

        /// Spec: WHATWG DOM §4.11, split a `Text` node with the live range steps.
        ///
        /// A parentless node still splits: the tail node is returned detached and
        /// only the character data changes. Points past the split inside `node`
        /// move to the tail; when the node is linked, the parent point at the
        /// insertion index advances by one (§4.11 step 7.4–7.5).
        fn split_text_node(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
            if self.node_kind(node)? != 3 {
                return Err(DomHostError::TypeMismatch(
                    "node is not a Text node".to_owned(),
                ));
            }
            let length = self.node_len(node)?;
            if offset > length {
                return Err(DomHostError::IndexSize(
                    "offset is past the node's length".to_owned(),
                ));
            }
            let data = self.data(node)?;
            let head = Self::utf16_slice(&data, 0, offset);
            let tail = Self::utf16_slice(&data, offset, length);
            let created = self.new_data(3, &tail);
            self.set_data(node, &head)?;
            let Some(parent) = self.parent_of(node)? else {
                return Ok(created);
            };
            let index = self.child_index(parent, node)?;
            let after = index.checked_add(1).ok_or_else(Self::too_large)?;
            let next = self
                .child_list(parent)?
                .get(usize::try_from(after).unwrap_or(usize::MAX))
                .copied();
            self.insert_before(parent, created, next)?;
            for slot in &mut self.ranges {
                let Some(range) = &mut slot.range else {
                    continue;
                };
                for point in [&mut range.start, &mut range.end] {
                    if point.0 == node && point.1 > offset {
                        point.0 = created;
                        point.1 = point
                            .1
                            .checked_sub(offset)
                            .ok_or_else(|| Self::too_large())?;
                    }
                    if point.0 == parent && point.1 == after {
                        point.1 = point.1.checked_add(1).ok_or_else(|| Self::too_large())?;
                    }
                }
            }
            Ok(created)
        }

        /// Spec: WHATWG DOM §4.4, `normalize()`, with the §4.4 steps 5–6 range
        /// rewrites.
        fn normalize_node(&mut self, node: u64) -> Result<(), DomHostError> {
            self.any(node)?;
            let mut text_nodes = Vec::new();
            for candidate in self.preorder(node)? {
                if candidate != node && self.node_kind(candidate)? == 3 {
                    text_nodes.push(candidate);
                }
            }
            for text in text_nodes {
                if self.parent_of(text)?.is_none() {
                    continue;
                }
                let length = self.node_len(text)?;
                if length == 0 {
                    self.detach(text);
                    continue;
                }
                let mut following = Vec::new();
                let mut cursor = self.sibling_after(text)?;
                while let Some(current) = cursor {
                    if self.node_kind(current)? != 3 {
                        break;
                    }
                    following.push(current);
                    cursor = self.sibling_after(current)?;
                }
                let mut data = self.data(text)?;
                for current in &following {
                    data.push_str(&self.data(*current)?);
                }
                self.set_data(text, &data)?;
                let parent = self.parent_of(text)?.ok_or_else(|| {
                    DomHostError::Host("normalized text node has no parent".to_owned())
                })?;
                let mut offset = length;
                for current in &following {
                    let index = self.child_index(parent, *current)?;
                    for slot in &mut self.ranges {
                        let Some(range) = &mut slot.range else {
                            continue;
                        };
                        for point in [&mut range.start, &mut range.end] {
                            if point.0 == *current {
                                point.0 = text;
                                point.1 = offset
                                    .checked_add(point.1)
                                    .ok_or_else(|| Self::too_large())?;
                            } else if point.0 == parent && point.1 == index {
                                point.0 = text;
                                point.1 = offset;
                            }
                        }
                    }
                    offset = offset
                        .checked_add(self.node_len(*current)?)
                        .ok_or_else(|| Self::too_large())?;
                }
                for current in following {
                    self.detach(current);
                }
            }
            Ok(())
        }

        /// Spec: WHATWG DOM §5.6, the extract/clone steps.
        fn extract_range(
            &mut self,
            range: TestRange,
            clone: bool,
            target: Option<u64>,
        ) -> Result<u64, DomHostError> {
            use std::cmp::Ordering;
            let fragment = self.new_fragment();
            self.validate_point(range.start)?;
            self.validate_point(range.end)?;
            if self.tree_root(range.start.0)? != self.tree_root(range.end.0)? {
                return Err(DomHostError::WrongDocument(
                    "boundary points are in different trees".to_owned(),
                ));
            }
            if self.point_order(range.start, range.end)? == Ordering::Greater {
                return Err(DomHostError::IndexSize(
                    "the start is after the end".to_owned(),
                ));
            }
            if range.start == range.end {
                return Ok(fragment);
            }
            if range.start.0 == range.end.0 && self.is_char_data(range.start.0)? {
                let data = self.data(range.start.0)?;
                let picked = Self::utf16_slice(&data, range.start.1, range.end.1);
                let kind = self.node_kind(range.start.0)?;
                let cloned = self.new_data(kind, &picked);
                self.link(fragment, cloned);
                if !clone {
                    let kept = format!(
                        "{}{}",
                        Self::utf16_slice(&data, 0, range.start.1),
                        Self::utf16_slice(&data, range.end.1, Self::utf16_len(&data)),
                    );
                    self.set_data(range.start.0, &kept)?;
                }
                return Ok(fragment);
            }
            let common = self.common_ancestor(range.start, range.end)?;
            let first_partial = self.partial_child(common, range.start.0, range.end.0)?;
            let last_partial = self.partial_child(common, range.end.0, range.start.0)?;
            let contained = self.contained_children(common, range.start, range.end)?;
            for child in &contained {
                if self.node_kind(*child)? == 10 {
                    return Err(DomHostError::HierarchyRequest(
                        "a document type cannot be extracted".to_owned(),
                    ));
                }
            }
            if !clone && let Some(target) = target {
                let caret = self.deletion_caret(range.start, range.end)?;
                self.store_range(
                    target,
                    TestRange {
                        start: caret,
                        end: caret,
                    },
                )?;
            }
            if let Some(node) = first_partial {
                if self.is_char_data(node)? {
                    let data = self.data(node)?;
                    let length = Self::utf16_len(&data);
                    let picked = Self::utf16_slice(&data, range.start.1, length);
                    let kind = self.node_kind(node)?;
                    let cloned = self.new_data(kind, &picked);
                    self.link(fragment, cloned);
                    if !clone {
                        let head = Self::utf16_slice(&data, 0, range.start.1);
                        self.set_data(node, &head)?;
                    }
                } else {
                    let shallow = self.clone_subtree(node, false)?;
                    self.link(fragment, shallow);
                    let subrange = TestRange {
                        start: range.start,
                        end: (node, self.node_len(node)?),
                    };
                    let subfragment = self.extract_range(subrange, clone, None)?;
                    self.link(shallow, subfragment);
                }
            }
            for child in contained {
                if clone {
                    let cloned = self.clone_subtree(child, true)?;
                    self.link(fragment, cloned);
                } else {
                    self.detach(child);
                    self.link(fragment, child);
                }
            }
            if let Some(node) = last_partial {
                if self.is_char_data(node)? {
                    let data = self.data(node)?;
                    let picked = Self::utf16_slice(&data, 0, range.end.1);
                    let kind = self.node_kind(node)?;
                    let cloned = self.new_data(kind, &picked);
                    self.link(fragment, cloned);
                    if !clone {
                        let tail = Self::utf16_slice(&data, range.end.1, Self::utf16_len(&data));
                        self.set_data(node, &tail)?;
                    }
                } else {
                    let shallow = self.clone_subtree(node, false)?;
                    self.link(fragment, shallow);
                    let subrange = TestRange {
                        start: (node, 0),
                        end: range.end,
                    };
                    let subfragment = self.extract_range(subrange, clone, None)?;
                    self.link(shallow, subfragment);
                }
            }
            Ok(fragment)
        }

        /// Spec: WHATWG DOM §5.6, the stringifier.
        fn stringify_range(&self, range: TestRange) -> Result<String, DomHostError> {
            use std::cmp::Ordering;
            self.validate_point(range.start)?;
            self.validate_point(range.end)?;
            if self.point_order(range.start, range.end)? == Ordering::Greater {
                return Err(DomHostError::IndexSize(
                    "the start is after the end".to_owned(),
                ));
            }
            if range.start.0 == range.end.0 && self.node_kind(range.start.0)? == 3 {
                let data = self.data(range.start.0)?;
                return Ok(Self::utf16_slice(&data, range.start.1, range.end.1));
            }
            let mut text = String::new();
            if self.node_kind(range.start.0)? == 3 {
                let data = self.data(range.start.0)?;
                text.push_str(&Self::utf16_slice(
                    &data,
                    range.start.1,
                    Self::utf16_len(&data),
                ));
            }
            let root = self.tree_root(range.start.0)?;
            for node in self.preorder(root)? {
                if self.node_kind(node)? != 3 {
                    continue;
                }
                let at_start = (node, 0);
                let at_end = (node, self.node_len(node)?);
                if self.point_order(at_start, range.start)? == Ordering::Greater
                    && self.point_order(at_end, range.end)? == Ordering::Less
                {
                    text.push_str(&self.data(node)?);
                }
            }
            if range.start.0 != range.end.0 && self.node_kind(range.end.0)? == 3 {
                let data = self.data(range.end.0)?;
                text.push_str(&Self::utf16_slice(&data, 0, range.end.1));
            }
            Ok(text)
        }

        fn insert_into_range(&mut self, handle: u64, node: u64) -> Result<(), DomHostError> {
            let range = self.range(handle)?;
            let start = range.start;
            self.validate_point(start)?;
            if self.node_kind(start.0)? == 8 {
                return Err(DomHostError::HierarchyRequest(
                    "a comment cannot be a start container for insertNode".to_owned(),
                ));
            }
            let start_is_text = self.node_kind(start.0)? == 3;
            if start_is_text && self.parent_of(start.0)?.is_none() {
                return Err(DomHostError::HierarchyRequest(
                    "a detached text node has nowhere to insert".to_owned(),
                ));
            }
            let initial_reference = if start_is_text {
                Some(start.0)
            } else {
                self.child_list(start.0)?
                    .get(usize::try_from(start.1).unwrap_or(usize::MAX))
                    .copied()
            };
            let parent = match initial_reference {
                Some(reference) => self.parent_of(reference)?.ok_or_else(|| {
                    DomHostError::InvalidNodeType("the reference has no parent".to_owned())
                })?,
                None => start.0,
            };
            let reference = if start_is_text {
                let created = self.split_text_at(start.0, start.1)?;
                if created == node {
                    self.next_sibling(node)?
                } else {
                    Some(created)
                }
            } else if initial_reference == Some(node) {
                self.next_sibling(node)?
            } else {
                initial_reference
            };
            if self.parent_of(node)?.is_some() {
                self.detach(node);
            }
            let added = if self.node_kind(node)? == 11 {
                u32::try_from(self.child_list(node)?.len()).map_err(|_| Self::too_large())?
            } else {
                1
            };
            let offset = match reference {
                Some(reference) => self.child_index(parent, reference)?,
                None => {
                    u32::try_from(self.child_list(parent)?.len()).map_err(|_| Self::too_large())?
                }
            };
            self.insert_before(parent, node, reference)?;
            let current = self.range(handle)?;
            if current.start == current.end {
                let end = (
                    parent,
                    offset.checked_add(added).ok_or_else(Self::too_large)?,
                );
                self.store_range(
                    handle,
                    TestRange {
                        start: current.start,
                        end,
                    },
                )?;
            }
            Ok(())
        }
    }

    impl DomHost for TestDom {
        fn replace_data_range(
            &mut self,
            node: u64,
            offset: u32,
            count: u32,
            data: &str,
        ) -> Result<(), DomHostError> {
            self.replace_data_run(node, offset, count, data)
        }

        fn replace_all(&mut self, parent: u64, node: Option<u64>) -> Result<(), DomHostError> {
            self.replace_all_run(parent, node)
        }

        fn create_element(&mut self, name: &str) -> Result<u64, DomHostError> {
            Ok(self.element(name))
        }

        fn create_element_ns(
            &mut self,
            namespace: Option<&str>,
            qualified_name: &str,
        ) -> Result<u64, DomHostError> {
            let (namespace, prefix, local_name) =
                Self::namespace_parts(namespace, qualified_name, false)?;
            Ok(self.allocate(TestNode {
                kind: 1,
                name: local_name,
                namespace,
                prefix,
                text: String::new(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn create_text(&mut self, data: &str) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 3,
                name: "#text".to_owned(),
                namespace: None,
                prefix: None,
                text: data.to_owned(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn create_document_fragment(&mut self) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 11,
                name: "#document-fragment".to_owned(),
                namespace: None,
                prefix: None,
                text: String::new(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn create_cdata_section_in(
            &mut self,
            _document: u64,
            data: &str,
        ) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 4,
                name: "#cdata-section".to_owned(),
                namespace: None,
                prefix: None,
                text: data.to_owned(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn create_comment(&mut self, data: &str) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 8,
                name: "#comment".to_owned(),
                namespace: None,
                prefix: None,
                text: data.to_owned(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn create_document_type(
            &mut self,
            name: &str,
            public_id: &str,
            system_id: &str,
        ) -> Result<u64, DomHostError> {
            Ok(self.allocate(TestNode {
                kind: 10,
                name: name.to_owned(),
                namespace: None,
                prefix: None,
                text: String::new(),
                public_id: public_id.to_owned(),
                system_id: system_id.to_owned(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn append_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
            self.insert_before(parent, child, None).map(|_| ())
        }

        fn insert_before(
            &mut self,
            parent: u64,
            node: u64,
            child: Option<u64>,
        ) -> Result<u64, DomHostError> {
            let parent_index = self.any(parent)?;
            let node_index = self.any(node)?;
            if !matches!(self.nodes[parent_index].kind, 1 | 9 | 11) {
                return Err(DomHostError::HierarchyRequest(
                    "parent cannot hold children".to_owned(),
                ));
            }
            if let Some(reference) = child
                && self.nodes[self.any(reference)?].parent != Some(parent)
            {
                return Err(DomHostError::NotFound(
                    "child is not in the parent".to_owned(),
                ));
            }
            let mut cursor = Some(parent);
            while let Some(current) = cursor {
                if current == node {
                    return Err(DomHostError::HierarchyRequest(
                        "node would contain its parent".to_owned(),
                    ));
                }
                cursor = self
                    .node_index(current)
                    .and_then(|index| self.nodes[index].parent);
            }
            let node_kind = self.nodes[node_index].kind;
            let parent_kind = self.nodes[parent_index].kind;
            if node_kind == 9 {
                return Err(DomHostError::HierarchyRequest(
                    "a document has no parent".to_owned(),
                ));
            }
            if node_kind == 10 && parent_kind != 9 {
                return Err(DomHostError::HierarchyRequest(
                    "a doctype's parent must be a document".to_owned(),
                ));
            }
            if parent_kind == 9 {
                if node_kind == 3 {
                    return Err(DomHostError::HierarchyRequest(
                        "text cannot be a document child".to_owned(),
                    ));
                }
                if self.nodes[parent_index].children.iter().any(|existing| {
                    *existing != node
                        && self.nodes[*existing as usize].kind == node_kind
                        && matches!(node_kind, 1 | 10)
                }) {
                    return Err(DomHostError::HierarchyRequest(
                        "the document already has this node kind".to_owned(),
                    ));
                }
            }
            if child == Some(node) {
                return Ok(node);
            }
            let moving = if node_kind == 11 {
                std::mem::take(&mut self.nodes[node_index].children)
            } else {
                vec![node]
            };
            for item in &moving {
                self.detach(*item);
            }
            let position = match child {
                Some(reference) => self.nodes[parent_index]
                    .children
                    .iter()
                    .position(|existing| *existing == reference)
                    .unwrap_or(self.nodes[parent_index].children.len()),
                None => self.nodes[parent_index].children.len(),
            };
            for (offset, item) in moving.iter().enumerate() {
                self.nodes[parent_index]
                    .children
                    .insert(position + offset, *item);
                self.nodes[*item as usize].parent = Some(parent);
            }
            Ok(node)
        }

        fn replace_child(
            &mut self,
            parent: u64,
            node: u64,
            child: u64,
        ) -> Result<u64, DomHostError> {
            let child_index = self.any(child)?;
            if self.nodes[child_index].parent != Some(parent) {
                return Err(DomHostError::NotFound(
                    "child is not in the parent".to_owned(),
                ));
            }
            if node == child {
                return Ok(child);
            }
            let reference = self.next_sibling(child)?;
            self.remove_child(parent, child)?;
            self.insert_before(parent, node, reference)?;
            Ok(child)
        }

        fn clone_node(&mut self, handle: u64, deep: bool) -> Result<u64, DomHostError> {
            self.clone_into(handle, deep)
        }

        fn import_node(&mut self, doc: u64, handle: u64, deep: bool) -> Result<u64, DomHostError> {
            if doc != 0 {
                return Err(DomHostError::NotFound("unknown document".to_owned()));
            }
            if matches!(self.nodes[self.any(handle)?].kind, 9 | 11) {
                return Err(DomHostError::NotSupported(
                    "importNode cannot import Document or ShadowRoot".to_owned(),
                ));
            }
            self.clone_into(handle, deep)
        }

        fn doctype(&mut self) -> Result<Option<u64>, DomHostError> {
            Ok(self.nodes[0]
                .children
                .iter()
                .copied()
                .find(|child| self.nodes[*child as usize].kind == 10))
        }

        fn doctype_public_id(&mut self, handle: u64) -> Result<String, DomHostError> {
            Ok(self.nodes[self.any(handle)?].public_id.clone())
        }

        fn doctype_system_id(&mut self, handle: u64) -> Result<String, DomHostError> {
            Ok(self.nodes[self.any(handle)?].system_id.clone())
        }

        fn get_element_by_id(&mut self, id: &str) -> Result<Option<u64>, DomHostError> {
            for (index, node) in self.nodes.iter().enumerate() {
                if node.kind == 1
                    && node
                        .attrs
                        .iter()
                        .any(|attr| attr.name == "id" && attr.value == id)
                {
                    return Ok(Some(u64::try_from(index).unwrap_or(u64::MAX)));
                }
            }
            Ok(None)
        }

        fn set_attribute(
            &mut self,
            handle: u64,
            name: &str,
            value: &str,
        ) -> Result<(), DomHostError> {
            let index = self.any(handle)?;
            if self.nodes[index].kind != 1 {
                return Err(DomHostError::TypeMismatch(
                    "node is not an element".to_owned(),
                ));
            }
            Self::check_attribute_name(name)?;
            let attrs = &mut self.nodes[index].attrs;
            if let Some(attr) = attrs.iter_mut().find(|attr| attr.name == name) {
                attr.value = value.to_owned();
            } else {
                attrs.push(TestAttr {
                    name: name.to_owned(),
                    local_name: name.to_owned(),
                    namespace: None,
                    prefix: None,
                    value: value.to_owned(),
                });
            }
            Ok(())
        }

        fn set_attribute_ns(
            &mut self,
            handle: u64,
            namespace: Option<&str>,
            qualified_name: &str,
            value: &str,
        ) -> Result<(), DomHostError> {
            let index = self.require_element(handle)?;
            let (namespace, prefix, local_name) =
                Self::namespace_parts(namespace, qualified_name, true)?;
            let attrs = &mut self.nodes[index].attrs;
            if let Some(attr) = attrs
                .iter_mut()
                .find(|attr| attr.namespace == namespace && attr.local_name == local_name)
            {
                attr.value = value.to_owned();
                return Ok(());
            }
            let name = match &prefix {
                Some(prefix) => format!("{prefix}:{local_name}"),
                None => local_name.clone(),
            };
            attrs.push(TestAttr {
                name,
                local_name,
                namespace,
                prefix,
                value: value.to_owned(),
            });
            Ok(())
        }

        fn get_attribute_ns(
            &mut self,
            handle: u64,
            namespace: Option<&str>,
            local_name: &str,
        ) -> Result<Option<String>, DomHostError> {
            let index = self.require_element(handle)?;
            let namespace = namespace.filter(|value| !value.is_empty());
            Ok(self.nodes[index]
                .attrs
                .iter()
                .find(|attr| {
                    attr.namespace.as_deref() == namespace && attr.local_name == local_name
                })
                .map(|attr| attr.value.clone()))
        }

        fn remove_attribute_ns(
            &mut self,
            handle: u64,
            namespace: Option<&str>,
            local_name: &str,
        ) -> Result<(), DomHostError> {
            let index = self.require_element(handle)?;
            let namespace = namespace
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            self.nodes[index]
                .attrs
                .retain(|attr| !(attr.namespace == namespace && attr.local_name == local_name));
            Ok(())
        }

        fn attribute_names_ns(&mut self, handle: u64) -> Result<Vec<AttributeName>, DomHostError> {
            let index = self.require_element(handle)?;
            Ok(self.nodes[index]
                .attrs
                .iter()
                .map(|attr| AttributeName {
                    name: attr.name.clone(),
                    local_name: attr.local_name.clone(),
                    prefix: attr.prefix.clone(),
                    namespace: attr.namespace.clone(),
                })
                .collect())
        }

        fn create_attribute_ns(
            &mut self,
            namespace: Option<&str>,
            qualified_name: &str,
            value: &str,
        ) -> Result<AttributeValue, DomHostError> {
            let (namespace, prefix, local_name) =
                Self::namespace_parts(namespace, qualified_name, true)?;
            let name = match &prefix {
                Some(prefix) => format!("{prefix}:{local_name}"),
                None => local_name.clone(),
            };
            Ok(AttributeValue {
                name,
                local_name,
                prefix,
                namespace,
                value: value.to_owned(),
            })
        }

        fn create_attribute(
            &mut self,
            name: &str,
            value: &str,
        ) -> Result<AttributeValue, DomHostError> {
            if name.is_empty()
                || name
                    .chars()
                    .any(|c| c.is_ascii_whitespace() || matches!(c, '\0' | '/' | '=' | '>'))
            {
                return Err(DomHostError::InvalidCharacter(
                    "the name is not a valid DOM name".to_owned(),
                ));
            }
            Ok(AttributeValue {
                name: name.to_owned(),
                local_name: name.to_owned(),
                prefix: None,
                namespace: None,
                value: value.to_owned(),
            })
        }

        fn document_is_html(&mut self, _document: u64) -> Result<bool, DomHostError> {
            Ok(true)
        }

        fn document_content_type(&mut self, _document: u64) -> Result<String, DomHostError> {
            Ok("text/html".to_owned())
        }

        fn create_document(
            &mut self,
            namespace: Option<&str>,
            qualified_name: &str,
            _doctype: Option<u64>,
        ) -> Result<u64, DomHostError> {
            // `new Document()` asks for an empty XML document. A namespaced or
            // named `createDocument` is a second document this host does not
            // support, matching `createHTMLDocument`.
            if namespace.is_some() || !qualified_name.is_empty() {
                return Err(DomHostError::NotSupported(
                    "this host cannot create another document".to_owned(),
                ));
            }
            Ok(self.allocate(TestNode {
                kind: 9,
                name: "#document".to_owned(),
                namespace: None,
                prefix: None,
                text: String::new(),
                public_id: String::new(),
                system_id: String::new(),
                attrs: Vec::new(),
                parent: None,
                children: Vec::new(),
            }))
        }

        fn get_attribute(
            &mut self,
            handle: u64,
            name: &str,
        ) -> Result<Option<String>, DomHostError> {
            let index = self.any(handle)?;
            if self.nodes[index].kind != 1 {
                return Err(DomHostError::TypeMismatch(
                    "node is not an element".to_owned(),
                ));
            }
            Self::check_attribute_name(name)?;
            Ok(self.nodes[index]
                .attrs
                .iter()
                .find(|attr| attr.name == name)
                .map(|attr| attr.value.clone()))
        }

        fn query_selector(
            &mut self,
            scope: u64,
            selector: &str,
        ) -> Result<Option<u64>, DomHostError> {
            Ok(self.select(scope, selector)?.into_iter().next())
        }

        fn query_selector_all(
            &mut self,
            scope: u64,
            selector: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            self.select(scope, selector)
        }

        fn matches_selector(&mut self, element: u64, selector: &str) -> Result<bool, DomHostError> {
            self.matches_in_scope(element, selector)
        }

        fn closest(&mut self, element: u64, selector: &str) -> Result<Option<u64>, DomHostError> {
            let parts = parse_selector(selector).ok_or_else(|| {
                DomHostError::Syntax(format!("invalid test selector: {selector}"))
            })?;
            let mut current = Some(element);
            while let Some(node) = current {
                if self.part_matches(&parts, parts.len() - 1, node, Some(element)) {
                    return Ok(Some(node));
                }
                current = self.parent_element_of(node);
            }
            Ok(None)
        }

        fn get_elements_by_tag_name(
            &mut self,
            scope: u64,
            name: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            let all = name == "*";
            Ok(self
                .descendant_elements_of(scope)
                .into_iter()
                .filter(|node| {
                    all || self
                        .node_index(*node)
                        .is_some_and(|index| self.nodes[index].name.eq_ignore_ascii_case(name))
                })
                .collect())
        }

        fn get_elements_by_class_name(
            &mut self,
            scope: u64,
            names: &str,
        ) -> Result<Vec<u64>, DomHostError> {
            let tokens: Vec<&str> = names.split_ascii_whitespace().collect();
            if tokens.is_empty() {
                return Ok(Vec::new());
            }
            Ok(self
                .descendant_elements_of(scope)
                .into_iter()
                .filter(|node| {
                    self.attr(*node, "class").is_some_and(|classes| {
                        let classes: Vec<&str> = classes.split_ascii_whitespace().collect();
                        tokens.iter().all(|token| classes.contains(token))
                    })
                })
                .collect())
        }

        fn text_content(&mut self, handle: u64) -> Result<String, DomHostError> {
            self.any(handle)?;
            Ok(self.text_of(handle))
        }

        fn set_text_content(&mut self, handle: u64, text: &str) -> Result<(), DomHostError> {
            let index = self.any(handle)?;
            match self.nodes[index].kind {
                9 | 10 => Ok(()),
                3 | 8 => {
                    self.nodes[index].text = text.to_owned();
                    Ok(())
                }
                _ => {
                    let old = std::mem::take(&mut self.nodes[index].children);
                    for child in &old {
                        if let Some(child_index) = self.node_index(*child) {
                            self.nodes[child_index].parent = None;
                        }
                    }
                    if !text.is_empty() {
                        let child = self.create_text(text)?;
                        self.link(handle, child);
                    }
                    Ok(())
                }
            }
        }

        fn split_text(&mut self, node: u64, offset: u32) -> Result<u64, DomHostError> {
            self.split_text_node(node, offset)
        }

        fn whole_text(&mut self, node: u64) -> Result<String, DomHostError> {
            self.whole_text_run(node)
        }

        fn normalize(&mut self, node: u64) -> Result<(), DomHostError> {
            self.normalize_node(node)
        }

        fn remove_child(&mut self, parent: u64, child: u64) -> Result<(), DomHostError> {
            let parent_index = self.any(parent)?;
            let child_index = self.any(child)?;
            if self.nodes[child_index].parent != Some(parent) {
                return Err(DomHostError::NotFound(
                    "child is not in the parent".to_owned(),
                ));
            }
            self.nodes[parent_index]
                .children
                .retain(|node| *node != child);
            self.nodes[child_index].parent = None;
            Ok(())
        }

        fn node_type(&mut self, handle: u64) -> Result<u16, DomHostError> {
            Ok(self.nodes[self.any(handle)?].kind)
        }

        fn node_name(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.any(handle)?;
            let node = &self.nodes[index];
            if node.kind == 1 {
                let tag = node.qualified_name();
                if node.namespace.as_deref() == Some(Self::TEST_HTML_NAMESPACE) {
                    Ok(tag.to_ascii_uppercase())
                } else {
                    Ok(tag)
                }
            } else {
                Ok(node.name.clone())
            }
        }

        fn handle_of_document(&mut self) -> u64 {
            0
        }

        fn document_element(&mut self) -> Result<Option<u64>, DomHostError> {
            let Some(root) = self.nodes.first() else {
                return Ok(None);
            };
            Ok(root.children.iter().copied().find(|child| {
                self.node_index(*child)
                    .is_some_and(|index| self.nodes[index].kind == 1)
            }))
        }

        fn body(&mut self) -> Result<Option<u64>, DomHostError> {
            let Some(html) = self.document_element()? else {
                return Ok(None);
            };
            let index = self.any(html)?;
            Ok(self.nodes[index].children.first().copied())
        }

        fn parent(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            Ok(self.nodes[self.any(handle)?].parent)
        }

        fn child_nodes(&mut self, handle: u64) -> Result<Vec<u64>, DomHostError> {
            Ok(self.nodes[self.any(handle)?].children.clone())
        }

        fn first_child(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            Ok(self.nodes[self.any(handle)?].children.first().copied())
        }

        fn next_sibling(&mut self, handle: u64) -> Result<Option<u64>, DomHostError> {
            let index = self.any(handle)?;
            let Some(parent) = self.nodes[index].parent else {
                return Ok(None);
            };
            let parent_index = self.any(parent)?;
            let siblings = &self.nodes[parent_index].children;
            let position = siblings.iter().position(|node| *node == handle);
            Ok(position.and_then(|position| siblings.get(position + 1).copied()))
        }

        fn remove_attribute(&mut self, handle: u64, name: &str) -> Result<(), DomHostError> {
            let index = self.require_element(handle)?;
            Self::check_attribute_name(name)?;
            self.nodes[index].attrs.retain(|attr| attr.name != name);
            Ok(())
        }

        fn attribute_names(&mut self, handle: u64) -> Result<Vec<String>, DomHostError> {
            let index = self.require_element(handle)?;
            Ok(self.nodes[index]
                .attrs
                .iter()
                .map(|attr| attr.name.clone())
                .collect())
        }

        fn local_name(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.require_element(handle)?;
            Ok(self.nodes[index].name.clone())
        }

        fn namespace_uri(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
            let index = self.require_element(handle)?;
            Ok(self.nodes[index].namespace.clone())
        }

        fn prefix(&mut self, handle: u64) -> Result<Option<String>, DomHostError> {
            let index = self.require_element(handle)?;
            Ok(self.nodes[index].prefix.clone())
        }

        fn inner_html(&mut self, handle: u64) -> Result<String, DomHostError> {
            let index = self.require_element(handle)?;
            let children = self.nodes[index].children.clone();
            let mut out = String::new();
            self.serialize_nodes(&children, &mut out);
            Ok(out)
        }

        fn set_inner_html(&mut self, handle: u64, html: &str) -> Result<(), DomHostError> {
            let index = self.require_element(handle)?;
            let parsed = self.parse_fragment(html)?;
            let old = std::mem::take(&mut self.nodes[index].children);
            for child in &old {
                if let Some(child_index) = self.node_index(*child) {
                    self.nodes[child_index].parent = None;
                }
            }
            for node in parsed {
                self.link(handle, node);
            }
            Ok(())
        }

        fn outer_html(&mut self, handle: u64) -> Result<String, DomHostError> {
            self.require_element(handle)?;
            let mut out = String::new();
            self.serialize_nodes(&[handle], &mut out);
            Ok(out)
        }

        fn create_range(&mut self, document: u64) -> Result<u64, DomHostError> {
            if self.node_kind(document)? != 9 {
                return Err(DomHostError::TypeMismatch(
                    "createRange needs a document".to_owned(),
                ));
            }
            self.add_range(TestRange {
                start: (document, 0),
                end: (document, 0),
            })
        }

        fn range_release(&mut self, range: u64) -> Result<(), DomHostError> {
            self.release_range(range)
        }

        fn range_start_container(&mut self, range: u64) -> Result<u64, DomHostError> {
            Ok(self.range(range)?.start.0)
        }

        fn range_start_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
            Ok(self.range(range)?.start.1)
        }

        fn range_end_container(&mut self, range: u64) -> Result<u64, DomHostError> {
            Ok(self.range(range)?.end.0)
        }

        fn range_end_offset(&mut self, range: u64) -> Result<u32, DomHostError> {
            Ok(self.range(range)?.end.1)
        }

        fn range_collapsed(&mut self, range: u64) -> Result<bool, DomHostError> {
            let value = self.range(range)?;
            Ok(value.start == value.end)
        }

        fn range_common_ancestor(&mut self, range: u64) -> Result<u64, DomHostError> {
            let value = self.range(range)?;
            self.common_ancestor(value.start, value.end)
        }

        fn range_set_start(
            &mut self,
            range: u64,
            node: u64,
            offset: u32,
        ) -> Result<(), DomHostError> {
            self.set_range_start(range, (node, offset))
        }

        fn range_set_end(
            &mut self,
            range: u64,
            node: u64,
            offset: u32,
        ) -> Result<(), DomHostError> {
            self.set_range_end(range, (node, offset))
        }

        fn range_set_start_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            let point = self.sibling_point(node, 0)?;
            self.set_range_start(range, point)
        }

        fn range_set_start_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            let point = self.sibling_point(node, 1)?;
            self.set_range_start(range, point)
        }

        fn range_set_end_before(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            let point = self.sibling_point(node, 0)?;
            self.set_range_end(range, point)
        }

        fn range_set_end_after(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            let point = self.sibling_point(node, 1)?;
            self.set_range_end(range, point)
        }

        fn range_collapse(&mut self, range: u64, to_start: bool) -> Result<(), DomHostError> {
            let value = self.range(range)?;
            let point = if to_start { value.start } else { value.end };
            self.store_range(
                range,
                TestRange {
                    start: point,
                    end: point,
                },
            )
        }

        fn range_select_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            let parent = self.parent_of(node)?.ok_or_else(|| {
                DomHostError::InvalidNodeType("selected node has no parent".to_owned())
            })?;
            let index = self.child_index(parent, node)?;
            let end = index.checked_add(1).ok_or_else(Self::too_large)?;
            self.validate_point((parent, index))?;
            self.store_range(
                range,
                TestRange {
                    start: (parent, index),
                    end: (parent, end),
                },
            )
        }

        fn range_select_node_contents(
            &mut self,
            range: u64,
            node: u64,
        ) -> Result<(), DomHostError> {
            let length = self.node_len(node)?;
            self.validate_point((node, 0))?;
            self.store_range(
                range,
                TestRange {
                    start: (node, 0),
                    end: (node, length),
                },
            )
        }

        fn range_compare_point(
            &mut self,
            range: u64,
            node: u64,
            offset: u32,
        ) -> Result<i8, DomHostError> {
            use std::cmp::Ordering;
            let value = self.range(range)?;
            if self.tree_root(value.start.0)? != self.tree_root(node)? {
                return Err(DomHostError::WrongDocument(
                    "boundary points are in different trees".to_owned(),
                ));
            }
            self.validate_point((node, offset))?;
            let point = (node, offset);
            let order = if self.point_order(point, value.start)? == Ordering::Less {
                Ordering::Less
            } else if self.point_order(point, value.end)? == Ordering::Greater {
                Ordering::Greater
            } else {
                Ordering::Equal
            };
            Ok(ordering_code(order))
        }

        fn range_compare_boundary_points(
            &mut self,
            range: u64,
            how: u16,
            source: u64,
        ) -> Result<i8, DomHostError> {
            let value = self.range(range)?;
            let source = self.range(source)?;
            if self.tree_root(value.start.0)? != self.tree_root(source.start.0)? {
                return Err(DomHostError::WrongDocument(
                    "boundary points are in different trees".to_owned(),
                ));
            }
            let (left, right) = match how {
                0 => (value.start, source.start),
                1 => (value.end, source.start),
                2 => (value.end, source.end),
                3 => (value.start, source.end),
                _ => {
                    return Err(DomHostError::NotSupported(
                        "the comparison method is not supported".to_owned(),
                    ));
                }
            };
            Ok(ordering_code(self.point_order(left, right)?))
        }

        fn range_clone_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
            let value = self.range(range)?;
            self.extract_range(value, true, None)
        }

        fn range_delete_contents(&mut self, range: u64) -> Result<(), DomHostError> {
            let value = self.range(range)?;
            self.extract_range(value, false, Some(range)).map(|_| ())
        }

        fn range_extract_contents(&mut self, range: u64) -> Result<u64, DomHostError> {
            let value = self.range(range)?;
            self.extract_range(value, false, Some(range))
        }

        fn range_insert_node(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
            self.insert_into_range(range, node)
        }

        fn range_surround_contents(
            &mut self,
            range: u64,
            new_parent: u64,
        ) -> Result<(), DomHostError> {
            let value = self.range(range)?;
            for node in self.partially_contained(value)? {
                if !self.is_char_data(node)? {
                    return Err(DomHostError::InvalidState(
                        "a partially contained element cannot be surrounded".to_owned(),
                    ));
                }
            }
            if matches!(self.node_kind(new_parent)?, 9..=11) {
                return Err(DomHostError::InvalidNodeType(
                    "the wrapper cannot be a document, doctype, or fragment".to_owned(),
                ));
            }
            let fragment = self.extract_range(value, false, Some(range))?;
            for child in self.child_list(new_parent)? {
                self.detach(child);
            }
            self.insert_into_range(range, new_parent)?;
            self.link(new_parent, fragment);
            self.range_select_node(range, new_parent)
        }

        fn range_to_string(&mut self, range: u64) -> Result<String, DomHostError> {
            let value = self.range(range)?;
            self.stringify_range(value)
        }

        fn range_is_point_in_range(
            &mut self,
            range: u64,
            node: u64,
            offset: u32,
        ) -> Result<bool, DomHostError> {
            use std::cmp::Ordering;
            let value = self.range(range)?;
            if self.tree_root(value.start.0)? != self.tree_root(node)? {
                return Ok(false);
            }
            if self.node_kind(node)? == 10 {
                return Err(DomHostError::InvalidNodeType(
                    "a DocumentType is not a boundary container".to_owned(),
                ));
            }
            if offset > self.node_len(node)? {
                return Err(DomHostError::IndexSize(
                    "offset is past the node's length".to_owned(),
                ));
            }
            let point = (node, offset);
            if self.point_order(point, value.start)? == Ordering::Less {
                return Ok(false);
            }
            if self.point_order(point, value.end)? == Ordering::Greater {
                return Ok(false);
            }
            Ok(true)
        }

        fn range_intersects_node(&mut self, range: u64, node: u64) -> Result<bool, DomHostError> {
            use std::cmp::Ordering;
            let value = self.range(range)?;
            if self.tree_root(value.start.0)? != self.tree_root(node)? {
                return Ok(false);
            }
            let Some(parent) = self.parent_of(node)? else {
                return Ok(true);
            };
            let index = self.child_index(parent, node)?;
            let after = index.checked_add(1).ok_or_else(Self::too_large)?;
            let before_end = self.point_order((parent, index), value.end)? == Ordering::Less;
            let after_start = self.point_order((parent, after), value.start)? == Ordering::Greater;
            Ok(before_end && after_start)
        }

        fn range_clone(&mut self, range: u64) -> Result<u64, DomHostError> {
            let value = self.range(range)?;
            self.add_range(value)
        }

        fn range_detach(&mut self, range: u64) -> Result<(), DomHostError> {
            // Spec: WHATWG DOM §5.6 — `detach` does nothing, so the handle stays
            // live; the lookup only reports a stale receiver.
            self.range(range).map(|_| ())
        }

        fn layout_box_metrics(
            &mut self,
            _element: u64,
        ) -> Result<crate::LayoutBoxMetrics, DomHostError> {
            if let Some(calls) = &self.metrics_calls {
                calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(crate::LayoutBoxMetrics::EMPTY)
        }

        fn layout_revision(&self) -> Option<u64> {
            self.layout_rev
                .as_ref()
                .map(|rev| rev.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    /// The spec's -1/0/1 comparison result (WHATWG DOM §5.6).
    fn ordering_code(ordering: std::cmp::Ordering) -> i8 {
        match ordering {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }

    fn assert_eval(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
        assert_eq!(eval(realm, source)?, expected, "{source}");
        Ok(())
    }

    #[test]
    fn dom_globals_are_absent_without_a_host() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eval(&mut realm, "typeof document", "undefined")?;
        assert_eval(&mut realm, "typeof Node", "undefined")?;
        Ok(())
    }

    #[test]
    fn dom_parser_reports_the_host_capability_and_web_idl_errors() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        for source in [
            "typeof DOMParser === 'function'",
            "Object.getPrototypeOf(new DOMParser()) === DOMParser.prototype",
            "DOMParser.prototype[Symbol.toStringTag] === 'DOMParser'",
            "typeof new DOMParser().parseFromString === 'function'",
            "DOMParser.length === 0",
            "new DOMParser().parseFromString.length === 2",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        // A host that owns one document cannot mint a second one, so the parser
        // reports its capability through `NotSupportedError`; the VM still owns
        // the Web IDL checks in front of the host call.
        for source in [
            "(function () {
               try { DOMParser(); return false; } catch (error) { return error instanceof TypeError; }
             })()",
            "(function () {
               try { new DOMParser().parseFromString('<p></p>'); return false; }
               catch (error) { return error instanceof TypeError; }
             })()",
            "(function () {
               try { new DOMParser().parseFromString('<p></p>', 'text/plain'); return false; }
               catch (error) { return error instanceof TypeError; }
             })()",
            "(function () {
               try { new DOMParser().parseFromString('<p></p>', 'text/html'); return false; }
               catch (error) { return error.name === 'NotSupportedError'; }
             })()",
            "(function () {
               try {
                 DOMParser.prototype.parseFromString.call(document, '<p></p>', 'text/html');
                 return false;
               } catch (error) { return error instanceof TypeError; }
             })()",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_document_and_wrappers_expose_real_tree_behavior() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        for source in [
            "typeof document === 'object'",
            "document.nodeType === 9",
            "document.nodeName === '#document'",
            "typeof document.createElement === 'function'",
            "typeof document.createTextNode === 'function'",
            "typeof document.getElementById === 'function'",
            "document.documentElement.nodeName === 'HTML'",
            "document.body.nodeName === 'BODY'",
            "document.documentElement.firstChild === document.body",
            "document.body.parentNode === document.documentElement",
            "typeof Object.getPrototypeOf(document.createElement('div')).setAttribute === 'function'",
            "Object.getPrototypeOf(document.createElement('div')) !==
             Object.getPrototypeOf(document.createTextNode('x'))",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        eval(
            &mut realm,
            "var app = document.createElement('div');
             app.setAttribute('id', 'app');
             var span = document.createElement('span');
             span.textContent = 'hi';
             app.appendChild(span);
             document.body.appendChild(app);
             var text = span.firstChild;",
        )?;

        for source in [
            "app.nodeType === 1",
            "app.nodeName === 'DIV'",
            "app.id === 'app'",
            "app.getAttribute('id') === 'app'",
            "app.getAttribute('missing') === null",
            "app.textContent === 'hi'",
            "span.parentNode === app",
            "app.firstChild === span",
            "app.nextSibling === null",
            "app.childNodes.length === 1",
            "app.childNodes[0] === span",
            "app.firstChild === app.firstChild",
            "document.getElementById('app') === app",
            "document.getElementById('missing') === null",
            "text.nodeType === 3",
            "text.nodeName === '#text'",
            "text.textContent === 'hi'",
            "document.textContent === null",
            "document.childNodes.length === 1",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        eval(&mut realm, "span.textContent = 'bye'")?;
        assert_eval(&mut realm, "app.textContent", "bye")?;
        assert_eval(&mut realm, "span.childNodes.length === 1", "true")?;

        eval(&mut realm, "var removed = app.removeChild(span)")?;
        for source in [
            "removed === span",
            "span.parentNode === null",
            "app.childNodes.length === 0",
            "app.textContent === ''",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        eval(
            &mut realm,
            "app.appendChild(document.createTextNode('x'));
             app.textContent = 'a';
             var replaced = app.childNodes.length === 1 &&
                            app.firstChild.nodeType === 3 && app.textContent === 'a';
             app.textContent = '';",
        )?;
        assert_eval(
            &mut realm,
            "replaced && app.childNodes.length === 0",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "document.createElement('p') !== document.createElement('p')",
            "true",
        )?;
        Ok(())
    }

    #[test]
    fn dom_element_reflection_property_shape() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var divProto = Object.getPrototypeOf(document.createElement('div'));
             var htmlProto = Object.getPrototypeOf(divProto);
             var elementProto = Object.getPrototypeOf(htmlProto);
             var nodeProto = Object.getPrototypeOf(elementProto);
             var text = document.createTextNode('x');
             var innerHtml = Object.getOwnPropertyDescriptor(elementProto, 'innerHTML');
             var outerHtml = Object.getOwnPropertyDescriptor(elementProto, 'outerHTML');
             var attributes = Object.getOwnPropertyDescriptor(elementProto, 'attributes');
             function throwsType(fn) {
               try { fn(); return false; } catch (e) { return e instanceof TypeError; }
             }",
        )?;

        for source in [
            // WHATWG DOM §4.6: `innerHTML` is a get/set accessor, configurable on
            // the prototype like every other Web IDL member. Web IDL §3.7.3 makes
            // interface members enumerable, unlike ECMA-262 built-ins.
            "typeof innerHtml.get === 'function'",
            "typeof innerHtml.set === 'function'",
            "innerHtml.enumerable === true",
            "innerHtml.configurable === true",
            "innerHtml.get.length === 0",
            "innerHtml.set.length === 1",
            // WHATWG HTML §4.5: `outerHTML` is a get/set accessor.
            "typeof outerHtml.get === 'function'",
            "typeof outerHtml.set === 'function'",
            "outerHtml.set.length === 1",
            // WHATWG DOM §4.4: `nodeValue` is a Node member with both halves.
            "typeof Object.getOwnPropertyDescriptor(nodeProto, 'nodeValue').get === 'function'",
            "typeof Object.getOwnPropertyDescriptor(nodeProto, 'nodeValue').set === 'function'",
            // WHATWG DOM §4.4/§4.6: localName/namespaceURI/prefix are Element
            // members (and Attr's own); ownerDocument is a Node member.
            "elementProto.hasOwnProperty('localName') === true",
            "elementProto.hasOwnProperty('namespaceURI') === true",
            "elementProto.hasOwnProperty('prefix') === true",
            "nodeProto.hasOwnProperty('localName') === false",
            "nodeProto.hasOwnProperty('namespaceURI') === false",
            "nodeProto.hasOwnProperty('prefix') === false",
            "nodeProto.hasOwnProperty('ownerDocument') === true",
            // Element-only members brand-check the receiver.
            "throwsType(function () { innerHtml.get.call(text); })",
            "throwsType(function () { innerHtml.set.call(text, '<i>'); })",
            "throwsType(function () { innerHtml.get.call(document); })",
            "throwsType(function () { innerHtml.set.call({}, '<i>'); })",
            "throwsType(function () { attributes.get.call(text); })",
            "throwsType(function () { attributes.get.call(7); })",
            // A document has no innerHTML at all: not on its chain, so undefined.
            "'innerHTML' in document === false",
            "document.innerHTML === undefined",
            "'outerHTML' in document === false",
            // Element-only attributes are absent on non-element nodes.
            "text.localName === undefined",
            "text.namespaceURI === undefined",
            "text.prefix === undefined",
            "text.ownerDocument === document",
            "document.ownerDocument === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_inner_html_round_trip_and_node_identity() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var div = document.createElement('div');
             document.body.appendChild(div);
             div.innerHTML = '<b class=\"hot\">hi</b>';
             var bold = div.firstChild;",
        )?;

        for source in [
            "div.innerHTML === '<b class=\"hot\">hi</b>'",
            "div.childNodes.length === 1",
            "bold.parentNode === div",
            "bold.tagName === 'B'",
            "bold.nodeName === 'B'",
            "bold.localName === 'b'",
            "bold.namespaceURI === 'http://www.w3.org/1999/xhtml'",
            "bold.prefix === null",
            "bold.outerHTML === '<b class=\"hot\">hi</b>'",
            "bold.ownerDocument === document",
            "bold.ownerDocument === bold.ownerDocument",
            "div.ownerDocument === document.documentElement.ownerDocument",
            "typeof div.outerHTML === 'string'",
            "'tagName' in div",
            // The setter parses into the receiver's current context: replacing
            // children leaves the receiver itself untouched.
            "(div.innerHTML = 'plain', div.innerHTML === 'plain' && div.childNodes.length === 1)",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // `document.title` reflects a title element and creates head/title on
        // first write (WHATWG HTML, `Document.title`).
        assert_eval(&mut realm, "document.title === ''", "true")?;
        eval(&mut realm, "document.title = 'Reflected'")?;
        for source in [
            "document.title === 'Reflected'",
            "document.documentElement.querySelector('title') !== null",
            "document.documentElement.querySelector('title').textContent === 'Reflected'",
            "document.documentElement.lastElementChild.localName === 'head'",
            // A second write updates the same title instead of adding another.
            "(document.title = 'Again', \
              document.documentElement.querySelectorAll('title').length === 1)",
            "document.title === 'Again'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_named_node_map_and_attribute_methods() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var el = document.createElement('p');
             el.setAttribute('id', 'x');
             el.setAttribute('data-k', 'v');
             el.className = 'one two';
             var attrs = el.attributes;",
        )?;

        for source in [
            "attrs instanceof NamedNodeMap",
            "el.attributes === attrs",
            "attrs.length === 3",
            "attrs[0] instanceof Attr",
            "attrs[0].name === 'id' && attrs[0].value === 'x'",
            "attrs[1].name === 'data-k' && attrs[1].value === 'v'",
            "attrs[2].name === 'class' && attrs[2].value === 'one two'",
            "attrs.item(0) === attrs[0]",
            "attrs.getNamedItem('id') === attrs[0]",
            // The qualified-name lookup follows the HTML lowercase rule.
            "attrs.getNamedItem('ID') === attrs[0]",
            "attrs.getNamedItem('missing') === null",
            "Object.getPrototypeOf(attrs[0]) === Attr.prototype",
            "'Attr' in window && 'NamedNodeMap' in window",
            "el.className === 'one two'",
            "el.getAttribute('class') === 'one two'",
            "document.createElement('p').className === ''",
            "el.hasAttribute('id') === true",
            "el.hasAttribute('nope') === false",
            "el.getAttributeNames().join(',') === 'id,data-k,class'",
            // The map is live: a later setAttribute shows through the same object.
            "(el.setAttribute('extra', ''), attrs.length === 4 && attrs[3].name === 'extra')",
            "el.removeAttribute('data-k') === undefined",
            "el.hasAttribute('data-k') === false",
            "el.getAttributeNames().join(',') === 'id,class,extra'",
            "attrs.length === 3 && attrs[2].name === 'extra'",
            // Missing attributes are a no-op, not an error.
            "el.removeAttribute('missing') === undefined",
            // toggleAttribute (WHATWG DOM §4.6), absent force.
            "el.toggleAttribute('hidden') === true",
            "el.getAttribute('hidden') === ''",
            "el.toggleAttribute('hidden') === false",
            "el.hasAttribute('hidden') === false",
            // Explicit force is idempotent and returns the current presence.
            "el.toggleAttribute('hidden', true) === true",
            "el.toggleAttribute('hidden', true) === true",
            "el.toggleAttribute('hidden', false) === false",
            "el.hasAttribute('hidden') === false",
            "el.toggleAttribute('hidden', false) === false",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // An invalid attribute name is the DOM's InvalidCharacterError even when
        // toggleAttribute would not have changed anything.
        assert_eval(
            &mut realm,
            "(() => { try { el.toggleAttribute('bad name', false); return 'none'; } \
              catch (e) { return e.name; } })()",
            "InvalidCharacterError",
        )?;
        Ok(())
    }

    #[test]
    fn dom_attr_nodes_are_live_and_detach_on_removal() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        // `createAttribute` lowercases, validates, and returns a detached Attr.
        eval(
            &mut realm,
            "var el = document.createElement('p');
             document.body.appendChild(el);
             var made = document.createAttribute('DATA-X');
             var madeAgain = document.createAttribute('DATA-X');",
        )?;
        for source in [
            "made instanceof Attr",
            "made.name === 'data-x'",
            "made.localName === 'data-x'",
            "made.prefix === null",
            "made.namespaceURI === null",
            "made.value === ''",
            "made.ownerElement === null",
            "made.specified === true",
            // Every createAttribute call makes a distinct object.
            "made !== madeAgain",
            "(made.value = 'v', made.value === 'v')",
            "made.ownerElement === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Attaching a detached attribute publishes it through the element.
        eval(&mut realm, "var replaced = el.setAttributeNode(made);")?;
        for source in [
            "replaced === null",
            "made.ownerElement === el",
            "el.getAttribute('data-x') === 'v'",
            "el.getAttributeNode('data-x') === made",
            "el.attributes.getNamedItem('data-x') === made",
            "el.attributes.item(0) === made",
            // Writing through the wrapper writes through the element.
            "(made.value = 'w', el.getAttribute('data-x') === 'w')",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // A replacement detaches the old Attr at its last value.
        eval(
            &mut realm,
            "var replacement = document.createAttribute('data-x');
             replacement.value = 'r';
             var displaced = el.setAttributeNode(replacement);",
        )?;
        for source in [
            "displaced === made",
            "made.ownerElement === null",
            "made.value === 'w'",
            "made.name === 'data-x'",
            "replacement.ownerElement === el",
            "el.getAttribute('data-x') === 'r'",
            "el.getAttributeNode('data-x') === replacement",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // `removeAttributeNode` returns the node and detaches it.
        eval(
            &mut realm,
            "var taken = el.removeAttributeNode(replacement);",
        )?;
        for source in [
            "taken === replacement",
            "replacement.ownerElement === null",
            "replacement.value === 'r'",
            "el.hasAttribute('data-x') === false",
            "el.getAttributeNode('data-x') === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // `removeAttribute` also detaches any wrapper that was handed out.
        eval(
            &mut realm,
            "el.setAttribute('id', 'node');
             var idAttr = el.getAttributeNode('id');
             el.removeAttribute('id');",
        )?;
        for source in [
            "idAttr.ownerElement === null",
            "idAttr.value === 'node'",
            "idAttr.name === 'id'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // `NamedNodeMap.removeNamedItem` returns the node and detaches it.
        eval(
            &mut realm,
            "el.setAttribute('data-k', 'v');
             var mapRemoved = el.attributes.removeNamedItem('data-k');",
        )?;
        for source in [
            "mapRemoved.name === 'data-k'",
            "mapRemoved.value === 'v'",
            "mapRemoved.ownerElement === null",
            "el.hasAttribute('data-k') === false",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        assert_eval(
            &mut realm,
            "(() => { try { el.attributes.removeNamedItem('data-k'); return 'none'; } \
              catch (e) { return e.name; } })()",
            "NotFoundError",
        )?;

        // Namespaced attributes keep their identity parts and are live.
        eval(
            &mut realm,
            "var nsAttr = document.createAttributeNS('urn:x', 'p:q');
             var nsReplaced = el.setAttributeNodeNS(nsAttr);",
        )?;
        for source in [
            "nsReplaced === null",
            "nsAttr.name === 'p:q'",
            "nsAttr.localName === 'q'",
            "nsAttr.prefix === 'p'",
            "nsAttr.namespaceURI === 'urn:x'",
            "nsAttr.ownerElement === el",
            "el.getAttributeNS('urn:x', 'q') === ''",
            "el.attributes.getNamedItemNS('urn:x', 'q') === nsAttr",
            "el.getAttributeNodeNS('urn:x', 'q') === nsAttr",
            "(nsAttr.value = 'nv', el.getAttributeNS('urn:x', 'q') === 'nv')",
            // A namespaced attribute is invisible to the unqualified lookup.
            "el.attributes.getNamedItem('p:q') === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        eval(
            &mut realm,
            "var nsRemoved = el.attributes.removeNamedItemNS('urn:x', 'q');",
        )?;
        for source in [
            "nsRemoved === nsAttr",
            "nsAttr.ownerElement === null",
            "nsAttr.value === 'nv'",
            "el.hasAttributeNS('urn:x', 'q') === false",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // An attribute already owned by another element is InUseAttributeError.
        eval(
            &mut realm,
            "el.setAttribute('id', 'shared');
             var shared = el.getAttributeNode('id');
             var other = document.createElement('div');",
        )?;
        for source in [
            "shared.ownerElement === el",
            "shared !== idAttr",
            "shared.localName === 'id'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        assert_eval(
            &mut realm,
            "(() => { try { other.setAttributeNode(shared); return 'none'; } \
              catch (e) { return e.name; } })()",
            "InUseAttributeError",
        )?;

        // Outside the HTML namespace a qualified-name lookup is case-sensitive.
        eval(
            &mut realm,
            "var xml = document.createElementNS(null, 'x');
             xml.setAttributeNS(null, 'ID', '1');
             var xmlAttr = xml.getAttributeNode('ID');",
        )?;
        for source in [
            "xmlAttr !== null",
            "xmlAttr.name === 'ID'",
            "xmlAttr.value === '1'",
            "xml.getAttributeNode('id') === null",
            "xml.attributes.getNamedItem('id') === null",
            "xml.attributes.getNamedItem('ID') === xmlAttr",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Wrong receivers and non-Attr arguments are TypeErrors.
        assert_eval(
            &mut realm,
            "(() => { try { Element.prototype.setAttributeNode.call(document, shared); \
              return 'none'; } catch (e) { return e.name; } })()",
            "TypeError",
        )?;
        assert_eval(
            &mut realm,
            "(() => { try { el.setAttributeNode({}); return 'none'; } \
              catch (e) { return e.name; } })()",
            "TypeError",
        )?;
        assert_eval(
            &mut realm,
            "(() => { try { Attr.prototype.value.call(el); return 'none'; } \
              catch (e) { return e.name; } })()",
            "TypeError",
        )?;
        Ok(())
    }

    /// Spec: Web IDL §3.7.4.10 & WHATWG DOM §4.9 (`NamedNodeMap` `@@iterator`),
    /// plus WHATWG DOM §4.4 (`Node.prototype.baseURI` and `Attr.prototype.baseURI`).
    #[test]
    fn named_node_map_iterator_and_node_attr_base_uri() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        realm.set_url_base("https://example.org/docs/index.html")?;
        let out = eval(
            &mut realm,
            r"
            var el = document.createElement('div');
            el.setAttribute('id', 'hero');
            el.setAttribute('data-role', 'banner');
            document.body.appendChild(el);
            var sameIter = NamedNodeMap.prototype[Symbol.iterator] === Array.prototype.values;
            var spread = [...el.attributes].map(a => a.name + '=' + a.value).join(',');
            var forOf = [];
            for (const a of el.attributes) forOf.push(a.name);
            var attr = el.getAttributeNode('id');
            var detached = document.createElement('span');
            var beforeBase = [document.baseURI, el.baseURI, attr.baseURI, detached.baseURI].join('|');
            var baseEl = document.createElement('base');
            baseEl.setAttribute('href', 'https://cdn.example.org/app/');
            document.documentElement.appendChild(baseEl);
            var afterBase = [document.baseURI, el.baseURI, attr.baseURI].join('|');
            [sameIter, spread, forOf.join(','), beforeBase, afterBase].join('||')
            ",
        )?;
        assert_eq!(
            out,
            "true||id=hero,data-role=banner||id,data-role||https://example.org/docs/index.html|https://example.org/docs/index.html|https://example.org/docs/index.html|https://example.org/docs/index.html||https://cdn.example.org/app/|https://cdn.example.org/app/|https://cdn.example.org/app/"
        );
        Ok(())
    }

    /// Moving-GC safety regression: `appendChild` returns the appended node
    /// wrapper even when `connectedCallback` triggers minor collections inside
    /// `ce_after_tree_mutation`.
    #[test]
    fn custom_element_append_child_roots_result_across_gc_in_connected_callback()
    -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        let out = eval(
            &mut realm,
            r"
            var log = [];
            class GcBox extends HTMLElement {
              connectedCallback() {
                var count = 0;
                for (var i = 0; i < 600; i++) {
                  var tmp = { i: i, s: 'v' + i };
                  count += tmp.i >= 0 ? 1 : 0;
                }
                log.push('connected:' + this.isConnected + ':' + count);
              }
            }
            customElements.define('gc-box', GcBox);
            var el = document.createElement('gc-box');
            var returned = document.body.appendChild(el);
            (returned === el) + '|' + returned.isConnected + '|' + log.join(',')
            ",
        )?;
        assert_eq!(out, "true|true|connected:true:600");
        Ok(())
    }

    /// Moving-GC safety regression: queued nested custom-element reaction
    /// roots, lifecycle callbacks, and RegExp replace match arrays must stay
    /// rooted across minor collections inside callbacks and an explicit major
    /// collection between evaluations.
    #[test]
    fn nested_custom_element_reaction_roots_survive_minor_and_major_gc() -> Result<(), VmError> {
        let mut realm = Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 256 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var gcLog = [];
            class GcLeaf extends HTMLElement {
              connectedCallback() {
                var junk = [];
                for (var i = 0; i < 500; i++) junk.push({ i: i, s: 'leaf' + i });
                gcLog.push('leaf:' + this.isConnected);
              }
              disconnectedCallback() { gcLog.push('leaf-off'); }
            }
            class GcBranch extends HTMLElement {
              connectedCallback() {
                gcLog.push('branch');
                var one = document.createElement('gc-leaf');
                var two = document.createElement('gc-leaf');
                this.appendChild(one);
                this.appendChild(two);
                var replaced = 'a-b-c'.replace(/-/g, function () {
                  var junk = [];
                  for (var j = 0; j < 500; j++) junk.push({ j: j, s: 'rep' + j });
                  return '+';
                });
                gcLog.push('replace:' + replaced);
              }
              disconnectedCallback() { gcLog.push('branch-off'); }
            }
            customElements.define('gc-leaf', GcLeaf);
            customElements.define('gc-branch', GcBranch);
            ",
        )?;
        realm.collect_minor()?;
        realm.collect_major()?;
        let out = eval(
            &mut realm,
            r"
            var branch = document.createElement('gc-branch');
            var returned = document.body.appendChild(branch);
            (returned === branch) + '|' + returned.isConnected + '|' + gcLog.join(',')
            ",
        )?;
        assert_eq!(out, "true|true|branch,replace:a+b+c,leaf:true,leaf:true");
        realm.collect_minor()?;
        realm.collect_major()?;
        let after = eval(
            &mut realm,
            r"
            branch.remove();
            gcLog.slice(-3).join(',')
            ",
        )?;
        assert_eq!(after, "branch-off,leaf-off,leaf-off");
        Ok(())
    }

    #[test]
    fn dom_node_value_rules_match_the_interface() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var text = document.createTextNode('data');
             var comment = document.createComment('note');
             var element = document.createElement('div');
             var fragment = document.createDocumentFragment();
             var doctype = document.createDocumentType('html', '', '');
             var div = document.createElement('div');
             div.textContent = 'kept';
             document.body.appendChild(div);",
        )?;

        for source in [
            "text.nodeValue === 'data'",
            "comment.nodeValue === 'note'",
            "element.nodeValue === null",
            "document.nodeValue === null",
            "fragment.nodeValue === null",
            "doctype.nodeValue === null",
            // Setter: character data is replaced through the host.
            "(text.nodeValue = 'next', text.nodeValue === 'next' && text.data === 'next')",
            "(comment.nodeValue = 'other', comment.nodeValue === 'other')",
            // A null value acts as the empty string, not the text 'null'.
            "(text.nodeValue = null, text.nodeValue === '')",
            "(text.nodeValue = 42, text.nodeValue === '42')",
            // Setting on an element, document, fragment, or doctype is a no-op.
            "(element.nodeValue = 'ignored', element.nodeValue === null)",
            "(document.nodeValue = 'ignored', document.nodeValue === null)",
            "(fragment.nodeValue = 'ignored', fragment.nodeValue === null)",
            "(doctype.nodeValue = 'ignored', doctype.nodeValue === null)",
            // The element's own children and text are untouched.
            "div.nodeValue === null && div.textContent === 'kept'",
            "(div.nodeValue = 'dropped', div.textContent === 'kept')",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_window_aliases_and_node_constants() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        for source in [
            "window === globalThis",
            "self === window",
            "window.document === document",
            "typeof Node === 'function'",
            "Node.ELEMENT_NODE === 1 && Node.TEXT_NODE === 3 && Node.COMMENT_NODE === 8",
            "Node.DOCUMENT_NODE === 9 && Node.DOCUMENT_TYPE_NODE === 10 \
             && Node.DOCUMENT_FRAGMENT_NODE === 11",
            "Node.prototype.isPrototypeOf(document)",
            "document.ELEMENT_NODE === 1 && document.COMMENT_NODE === 8",
            "(() => { try { Node(); return false; } catch (e) { return e instanceof TypeError; } })()",
            "(() => { try { new Node(); return false; } catch (e) { return e instanceof TypeError; } })()",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn canvas_2d_context_is_branded_and_same_object() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.install_dom(Box::new(TestDom::new()))?;
        assert_eval(
            &mut realm,
            "(() => {
               const c = document.createElement('canvas');
               const a = c.getContext('2d');
               if (a !== c.getContext('2d')) return 'identity';
               if (c.getContext('webgl') !== null) return 'webgl';
               if (c.getContext('2D') !== null) return 'case';
               if (c.width !== 300 || c.height !== 150) return 'default';
               c.setAttribute('width', '40');
               c.setAttribute('height', ' 10 ');
               if (c.width !== 40 || c.height !== 10) return 'reflect';
               c.setAttribute('width', 'nope');
               if (c.width !== 300) return 'invalid';
               if (a.fillStyle !== '#000000') return 'fill';
               a.fillStyle = 'green';
               a.fillStyle = 'not-a-color';
               if (a.fillStyle !== 'green') return 'ignore';
               if (Object.prototype.toString.call(a) !== '[object CanvasRenderingContext2D]') return 'brand';
               if (document.createElement('div').getContext !== undefined) return 'div';
               return 'ok';
             })()",
            "ok",
        )?;
        Ok(())
    }

    #[test]
    fn dom_without_element_child_reports_null_document_element_and_body() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.install_dom(Box::new(TestDom::new()))?;
        assert_eval(&mut realm, "typeof document", "object")?;
        assert_eval(&mut realm, "document.documentElement === null", "true")?;
        assert_eval(&mut realm, "document.body === null", "true")?;
        Ok(())
    }

    #[test]
    fn dom_rejects_invalid_receivers_and_forged_handles() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var divProto = Object.getPrototypeOf(document.createElement('div'));
             var elementProto = Object.getPrototypeOf(Object.getPrototypeOf(divProto));
             var nodeProto = Object.getPrototypeOf(elementProto);
             var setAttribute = elementProto.setAttribute;
             var appendChild = nodeProto.appendChild;
             var text = document.createTextNode('x');
             function throwsType(fn) {
               try { fn(); return false; } catch (e) { return e instanceof TypeError; }
             }
             function errorName(fn) {
               try { fn(); return 'none'; } catch (e) { return e.name; }
             }",
        )?;

        for source in [
            // A text wrapper reaches this method only through Element.prototype;
            // the host rejects the element brand with a TypeError.
            "throwsType(function () { setAttribute.call(text, 'id', 'y'); })",
            "throwsType(function () { setAttribute.call(7, 'id', 'y'); })",
            "throwsType(function () { setAttribute.call({}, 'id', 'y'); })",
            "throwsType(function () { appendChild.call(1, text); })",
            "throwsType(function () { appendChild.call(text, 1); })",
            "throwsType(function () { appendChild.call({}, text); })",
            // Handles are not numbers: a forged primitive names no wrapper.
            "throwsType(function () {
               var getter = Object.getOwnPropertyDescriptor(nodeProto, 'nodeType').get;
               return getter.call(1);
             })",
            // A forged wrapper is an ordinary object, not the DOM brand.
            "throwsType(function () {
               var fake = Object.create(elementProto);
               return fake.nodeType;
             })",
            "document.body.appendChild(document.createTextNode('y')); 'none'",
        ] {
            if source.ends_with("'none'") {
                assert_eval(&mut realm, source, "none")?;
            } else {
                assert_eval(&mut realm, source, "true")?;
            }
        }

        assert_eval(
            &mut realm,
            "errorName(function () { document.body.appendChild(document); })",
            "HierarchyRequestError",
        )?;
        assert_eval(
            &mut realm,
            "errorName(function () { document.body.removeChild(document.createElement('p')); })",
            "NotFoundError",
        )?;
        Ok(())
    }

    #[test]
    fn dom_events_construct_with_real_slots() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "function throwsType(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
             var plain = new Event('x');
             var bubbling = new Event('x', { bubbles: true, cancelable: true });
             var custom = new CustomEvent('x', { detail: { a: 1 } });",
        )?;

        for source in [
            "typeof Event === 'function'",
            "typeof CustomEvent === 'function'",
            "plain instanceof Event",
            "custom instanceof Event",
            "custom instanceof CustomEvent",
            "Object.getPrototypeOf(plain) === Event.prototype",
            "Object.getPrototypeOf(custom) === CustomEvent.prototype",
            "Object.getPrototypeOf(CustomEvent.prototype) === Event.prototype",
            "Object.getPrototypeOf(CustomEvent) === Event",
            "Event.NONE === 0 && Event.CAPTURING_PHASE === 1 && Event.AT_TARGET === 2 && Event.BUBBLING_PHASE === 3",
            "CustomEvent.AT_TARGET === 2",
            "plain.type === 'x'",
            "plain.bubbles === false",
            "bubbling.bubbles === true",
            "plain.cancelable === false",
            "bubbling.cancelable === true",
            "plain.defaultPrevented === false",
            "plain.isTrusted === false",
            "plain.target === null",
            "plain.currentTarget === null",
            "plain.eventPhase === 0",
            "plain.timeStamp > 0",
            "custom.detail.a === 1",
            "new CustomEvent('y').detail === null",
            "typeof plain.preventDefault === 'function'",
            "typeof plain.stopPropagation === 'function'",
            "typeof plain.stopImmediatePropagation === 'function'",
            "typeof plain.composedPath === 'function'",
            "plain.composedPath().length === 0",
            "plain.cancelBubble === false && plain.returnValue === true",
            "document.createElement('div').dispatchEvent(new Event('noListeners')) === true",
            "var lonely = new Event('lonely'); document.body.dispatchEvent(lonely); lonely.target === document.body",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Constructors reject calls without `new` and primitive init
        // dictionaries. An empty type is a valid DOMString (WHATWG DOM §2.2);
        // `preventDefault` needs `cancelable`.
        eval(
            &mut realm,
            "var uncanceled = new Event('u');
             uncanceled.preventDefault();
             var canceled = new Event('c', { cancelable: true });
             var returned = canceled.preventDefault();",
        )?;
        for source in [
            "throwsType(function () { Event('x'); })",
            "throwsType(function () { CustomEvent('x'); })",
            "throwsType(function () { new Event(); })",
            "throwsType(function () { new CustomEvent(); })",
            "new Event('').type === ''",
            "new CustomEvent('').type === ''",
            "throwsType(function () { new Event('x', 7); })",
            "uncanceled.defaultPrevented === false",
            "canceled.defaultPrevented === true",
            "returned === undefined",
            "var bubbleEvent = new Event('x'); bubbleEvent.cancelBubble = true; bubbleEvent.cancelBubble === true",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn transition_events_construct_and_fire() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "function throwsType(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
             var ended = new TransitionEvent('transitionend', {
               propertyName: 'opacity', elapsedTime: 0.05, pseudoElement: '',
               bubbles: true, cancelable: true,
             });",
        )?;
        for source in [
            "typeof TransitionEvent === 'function'",
            "ended instanceof TransitionEvent",
            "ended instanceof UIEvent",
            "ended instanceof Event",
            "Object.getPrototypeOf(ended) === TransitionEvent.prototype",
            "Object.getPrototypeOf(TransitionEvent.prototype) === UIEvent.prototype",
            "Object.getPrototypeOf(TransitionEvent) === UIEvent",
            "TransitionEvent.AT_TARGET === 2",
            "ended.type === 'transitionend'",
            "ended.propertyName === 'opacity'",
            "ended.elapsedTime === 0.05",
            "ended.pseudoElement === ''",
            "ended.bubbles === true && ended.cancelable === true",
            "ended.isTrusted === false",
            "new TransitionEvent('x').propertyName === ''",
            "new TransitionEvent('x').elapsedTime === 0",
            "new TransitionEvent('x').pseudoElement === ''",
            "new TransitionEvent('x').bubbles === false",
            "new TransitionEvent('x', { view: null, detail: 7 }).view === null",
            "new TransitionEvent('x', { view: null, detail: 7 }).detail === 7",
            "new TransitionEvent('x').view === null && new TransitionEvent('x').detail === 0",
            "throwsType(function () { TransitionEvent('x'); })",
            "throwsType(function () { new TransitionEvent('x', { view: {} }); })",
            "throwsType(function () { new TransitionEvent(); })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Host firing: trusted, bubbling, non-cancelable `transitionend` at
        // the target; the property handler runs at the target, then capture/
        // bubble listeners, then queued microtasks drain.
        eval(
            &mut realm,
            "var seen = [];
             document.body.ontransitionend = function (e) { seen.push('prop:' + e.propertyName); };
             document.body.addEventListener('transitionend', function (e) {
               seen.push('body:' + e.type + ':' + e.elapsedTime + ':' + e.pseudoElement
                 + ':' + e.bubbles + ':' + e.cancelable + ':' + e.isTrusted
                 + ':' + (e.target === document.body) + ':' + (e instanceof TransitionEvent)
                 + ':' + (e instanceof UIEvent) + ':' + (e.view === null) + ':' + e.detail);
               Promise.resolve().then(function () { seen.push('micro'); });
             });
             document.addEventListener('transitionend', function () { seen.push('doc'); });",
        )?;
        realm.fire_transition_end(body, "opacity", 0.05, "")?;
        assert_eval(
            &mut realm,
            "seen.join(',')",
            "prop:opacity,body:transitionend:0.05::true:false:true:true:true:true:true:0,doc,micro",
        )?;
        Ok(())
    }

    #[test]
    fn image_element_members_reflect_attributes() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var img = document.createElement('img');
             img.src = '/photo.png';
             img.alt = 'logo';
             img.srcset = 'photo2x.png 2x';
             img.width = 120;
             img.height = 80;",
        )?;
        for (source, expected) in [
            ("img.getAttribute('src')", "/photo.png"),
            ("img.alt", "logo"),
            ("img.srcset", "photo2x.png 2x"),
            ("String(img.width)", "120"),
            ("String(img.height)", "80"),
            ("img.getAttribute('width')", "120"),
            // Web IDL unsigned long wraps a negative value modulo 2^32.
            ("img.width = -5; String(img.width)", "4294967291"),
            ("img.alt = ''; img.hasAttribute('alt')", "true"),
        ] {
            assert_eval(&mut realm, source, expected)?;
        }
        Ok(())
    }

    #[test]
    fn host_mouse_events_are_trusted_and_report_cancellation() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let button = dom.element("button");
        dom.link(body, button);
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var seen = [];
             document.body.addEventListener('click', function (e) {
               seen.push(['body', e.type, e.isTrusted, e.bubbles, e.cancelable, e.composed,
                 e.detail, e.button, e.buttons, e.clientX, e.clientY,
                 e instanceof MouseEvent, e instanceof UIEvent, e.target === document.body,
                 e.currentTarget === document.body].join(':'));
             });
             document.addEventListener('click', function (e) {
               seen.push('doc:' + e.type + ':' + (e.target === document.body));
             });",
        )?;
        // Trusted, bubbling, cancelable click with the host's coordinates.
        let allowed = realm.fire_dom_mouse_event(body, HostMouseEvent::Click, 12.5, 34.0, 0)?;
        assert!(allowed, "an unhandled click is not canceled");
        assert_eval(
            &mut realm,
            "seen.join(',')",
            "body:click:true:true:true:true:1:0:0:12.5:34:true:true:true:true,\
             doc:click:true",
        )?;

        // mousedown reports buttons === 1 and detail 0.
        eval(
            &mut realm,
            "seen = [];
             document.body.addEventListener('mousedown', function (e) {
               seen.push(e.type + ':' + e.detail + ':' + e.buttons + ':' + e.button);
             });",
        )?;
        realm.fire_dom_mouse_event(body, HostMouseEvent::Down, 1.0, 2.0, 0)?;
        assert_eval(&mut realm, "seen.join(',')", "mousedown:0:1:0")?;

        // preventDefault suppresses the activation behavior.
        eval(
            &mut realm,
            "document.body.addEventListener('click', function (e) { e.preventDefault(); });",
        )?;
        let allowed = realm.fire_dom_mouse_event(body, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert!(!allowed, "preventDefault must suppress activation");

        // Microtasks queued by a listener drain before the host regains control.
        eval(
            &mut realm,
            "seen = [];
             document.body.addEventListener('mouseup', function () {
               Promise.resolve().then(function () { seen.push('micro'); });
             });",
        )?;
        realm.fire_dom_mouse_event(body, HostMouseEvent::Up, 0.0, 0.0, 0)?;
        assert_eval(&mut realm, "seen.join(',')", "micro")?;

        // Non-finite coordinates cannot leak NaN into the event.
        eval(
            &mut realm,
            "seen = [];
             var nanSeen = null;
             document.body.addEventListener('click', function (e) { nanSeen = e.clientX + ':' + e.clientY; });",
        )?;
        realm.fire_dom_mouse_event(body, HostMouseEvent::Click, f64::NAN, f64::INFINITY, 0)?;
        assert_eval(&mut realm, "nanSeen", "0:0")?;
        Ok(())
    }

    /// A host error inside a test setup is a harness failure, not a VM outcome.
    fn host_error(error: DomHostError) -> VmError {
        VmError::Host(format!("{error:?}"))
    }

    #[test]
    fn event_handler_content_attributes_run_at_the_target() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let button = dom.element("button");
        dom.link(body, button);
        dom.set_attribute(
            button,
            "onclick",
            "clicks++;\
             order.push('handler');\
             seen.push('handler:' + event.type + ':' + event.eventPhase\
               + ':' + (this === document.querySelector('button'))\
               + ':' + (event.currentTarget === this)\
               + ':' + (event.target === this));",
        )
        .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var clicks = 0; var seen = []; var order = [];
             document.addEventListener('click', function () { order.push('doc-capture'); }, true);
             var target = document.querySelector('button');
             target.addEventListener('click', function () { order.push('target-capture'); }, true);
             target.addEventListener('click', function () { order.push('target-bubble'); });",
        )?;

        let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 1.0, 2.0, 0)?;
        assert!(allowed, "a handler without `return false` does not cancel");
        assert_eval(&mut realm, "clicks", "1")?;
        assert_eval(
            &mut realm,
            "seen.join(',')",
            "handler:click:2:true:true:true",
        )?;
        // The handler is a bubble/AT_TARGET participant: it runs after the
        // capture listeners and before the target's bubble listeners.
        assert_eval(
            &mut realm,
            "order.join(',')",
            "doc-capture,target-capture,handler,target-bubble",
        )?;
        eval(&mut realm, "order = [];")?;

        // The compiled function is cached: a second dispatch runs the same one.
        realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 1.0, 2.0, 0)?;
        assert_eval(&mut realm, "clicks", "2")?;
        assert_eval(
            &mut realm,
            "seen.join(',')",
            "handler:click:2:true:true:true,handler:click:2:true:true:true",
        )?;
        assert_eval(
            &mut realm,
            "order.join(',')",
            "doc-capture,target-capture,handler,target-bubble",
        )?;
        Ok(())
    }

    #[test]
    fn event_handler_content_attribute_returning_false_cancels_the_event() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let button = dom.element("button");
        dom.link(body, button);
        dom.set_attribute(button, "onclick", "clicks++; return false;")
            .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(&mut realm, "var clicks = 0;")?;

        let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert!(!allowed, "`return false` from a content attribute cancels");
        assert_eval(&mut realm, "clicks", "1")?;

        // Only the boolean `false` cancels; a legacy `0` completion does not.
        eval(
            &mut realm,
            "document.querySelector('button').setAttribute('onclick', 'clicks++; return 0;')",
        )?;
        let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert!(allowed, "a non-boolean completion does not cancel");
        assert_eval(&mut realm, "clicks", "2")?;
        Ok(())
    }

    #[test]
    fn event_handler_content_attribute_on_ancestor_runs_while_bubbling() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let div = dom.element("div");
        let span = dom.element("span");
        dom.link(body, div);
        dom.link(div, span);
        dom.set_attribute(
            div,
            "onmouseover",
            "hits.push('div:' + (this === divRef) + ':' + event.eventPhase\
               + ':' + (event.target === spanRef));",
        )
        .map_err(host_error)?;
        dom.set_attribute(span, "onmouseover", "hits.push('span');")
            .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var hits = [];
             var divRef = document.querySelector('div');
             var spanRef = document.querySelector('span');",
        )?;

        // A bubbling dispatch from the child reaches both handlers, target first.
        eval(
            &mut realm,
            "spanRef.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));",
        )?;
        assert_eval(&mut realm, "hits.join(',')", "span,div:true:3:true")?;

        // A non-bubbling dispatch never leaves the target.
        eval(
            &mut realm,
            "hits = []; spanRef.dispatchEvent(new MouseEvent('mouseover'));",
        )?;
        assert_eval(&mut realm, "hits.join(',')", "span")?;
        Ok(())
    }

    #[test]
    fn event_handler_exception_does_not_stop_dispatch() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let button = dom.element("button");
        dom.link(body, button);
        dom.set_attribute(button, "onclick", "throw new Error('boom');")
            .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var seen = [];
             document.querySelector('button').addEventListener('click', function () {
               seen.push('listener');
             });",
        )?;

        let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert!(allowed, "a throwing handler does not cancel the event");
        assert_eval(&mut realm, "seen.join(',')", "listener")?;
        assert!(
            realm.dom_last_error_present()?,
            "the handler exception is recorded at web.dom.lastError"
        );
        Ok(())
    }

    #[test]
    fn event_handler_content_attribute_writes_replace_and_remove() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let button = dom.element("button");
        dom.link(body, button);
        dom.set_attribute(button, "onclick", "hits.push('first');")
            .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var hits = []; var button = document.querySelector('button');",
        )?;

        realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert_eval(&mut realm, "hits.join(',')", "first")?;

        // setAttribute replaces the compiled function instead of running the
        // stale body or both bodies.
        eval(
            &mut realm,
            "button.setAttribute('onclick', \"hits.push('second');\")",
        )?;
        realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert_eval(&mut realm, "hits.join(',')", "first,second")?;

        // removeAttribute disables the handler, and a later host click is not
        // canceled by a stale compiled entry.
        eval(&mut realm, "button.removeAttribute('onclick')")?;
        let allowed = realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert!(allowed);
        assert_eval(&mut realm, "hits.join(',')", "first,second")?;

        // Re-setting the attribute revives the handler.
        eval(
            &mut realm,
            "button.setAttribute('onclick', \"hits.push('third');\")",
        )?;
        realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert_eval(&mut realm, "hits.join(',')", "first,second,third")?;

        // A write that does not route through `setAttribute` (`Attr.value`) is
        // still seen: the cached source is revalidated against the live
        // attribute, so the new body replaces the compiled function.
        eval(
            &mut realm,
            "var attr = document.createAttribute('onclick');
             attr.value = \"hits.push('fourth');\";
             button.setAttributeNode(attr);
             attr.value = \"hits.push('fifth');\";",
        )?;
        realm.fire_dom_mouse_event(button, HostMouseEvent::Click, 0.0, 0.0, 0)?;
        assert_eval(&mut realm, "hits.join(',')", "first,second,third,fifth")?;
        Ok(())
    }

    #[test]
    fn event_handler_content_attribute_onload_runs_through_the_load_path() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let body = dom.add_skeleton();
        let script = dom.element("script");
        dom.link(body, script);
        dom.set_attribute(
            body,
            "onload",
            "loaded++;\
             what = (this === document.body) + ':' + event.type\
               + ':' + (event.target === document.body)\
               + ':' + (event.currentTarget === document.body);",
        )
        .map_err(host_error)?;
        realm.install_dom(Box::new(dom))?;
        eval(&mut realm, "var loaded = 0; var what = '';")?;

        realm.fire_dom_load(body)?;
        assert_eval(&mut realm, "loaded", "1")?;
        assert_eval(&mut realm, "what", "true:load:true:true")?;

        // While the content attribute is present it owns the handler, so a
        // window-linked IDL value never runs the same load twice.
        eval(&mut realm, "window.onload = function () { loaded += 10; };")?;
        realm.fire_dom_load(body)?;
        assert_eval(&mut realm, "loaded", "2")?;

        // A non-body element keeps its IDL `on<type>` property: the host fire
        // path invokes it when there is no content attribute.
        eval(
            &mut realm,
            "var idlLoads = 0;
             document.querySelector('script').onload = function () { idlLoads++; };",
        )?;
        realm.fire_dom_load(script)?;
        assert_eval(&mut realm, "idlLoads", "1")?;
        Ok(())
    }

    #[test]
    fn event_handler_content_attributes_cover_the_dispatch_types() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var hits = 0;
             var button = document.createElement('button');
             document.body.appendChild(button);",
        )?;

        let types = [
            "click",
            "dblclick",
            "mousedown",
            "mouseup",
            "mousemove",
            "mouseover",
            "mouseout",
            "mouseenter",
            "mouseleave",
            "input",
            "change",
            "submit",
            "reset",
            "focus",
            "blur",
            "focusin",
            "focusout",
            "keydown",
            "keyup",
            "keypress",
            "load",
            "error",
            "scroll",
            "wheel",
            "contextmenu",
            "pointerdown",
            "pointerup",
            "pointermove",
            "touchstart",
            "touchend",
        ];
        for type_name in types {
            eval(
                &mut realm,
                &format!(
                    "button.setAttribute('on{type_name}', 'hits++');\
                     button.dispatchEvent(new Event('{type_name}', {{ bubbles: true }}));"
                ),
            )?;
        }
        assert_eval(&mut realm, "hits", &types.len().to_string())?;
        Ok(())
    }

    #[test]
    fn dom_events_dispatch_order_and_phases() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var div = document.createElement('div');
            var span = document.createElement('span');
            div.appendChild(span);
            document.body.appendChild(div);
            var log = [];
            function label(node) {
              return node === span ? 'span'
                : node === div ? 'div'
                : node === document.body ? 'body'
                : node === document ? 'document' : 'other';
            }
            function record(name) {
              return function (event) {
                log.push(name + ':' + event.eventPhase + ':' + label(event.currentTarget)
                  + ':' + (event.target === span) + ':' + (event.currentTarget === null));
              };
            }
            document.addEventListener('ping', record('doc-c'), true);
            document.body.addEventListener('ping', record('body-c'), true);
            div.addEventListener('ping', record('div-c'), true);
            document.addEventListener('ping', record('doc-b'));
            document.body.addEventListener('ping', record('body-b'));
            div.addEventListener('ping', record('div-b'));
            span.addEventListener('ping', record('span-c'), true);
            span.addEventListener('ping', record('span-b'));
            var event = new Event('ping', { bubbles: true });
            var dispatched = span.dispatchEvent(event);
            var order = log.join(',');
            var phases = event.eventPhase + ':' + (event.target === span) + ':'
              + (event.currentTarget === null) + ':' + dispatched;
            ",
        )?;

        assert_eval(
            &mut realm,
            "order",
            "doc-c:1:document:true:false,body-c:1:body:true:false,\
             div-c:1:div:true:false,span-c:2:span:true:false,\
             span-b:2:span:true:false,div-b:3:div:true:false,\
             body-b:3:body:true:false,doc-b:3:document:true:false",
        )?;
        assert_eval(&mut realm, "phases", "0:true:true:true")?;

        // A non-bubbling event still visits capture listeners on the ancestor
        // path; only the bubble pass stops at the target.
        assert_eval(
            &mut realm,
            "log.length = 0;
             var plain = new Event('ping');
             span.dispatchEvent(plain);
             log.join('|')",
            "doc-c:1:document:true:false|body-c:1:body:true:false|\
             div-c:1:div:true:false|span-c:2:span:true:false|\
             span-b:2:span:true:false",
        )?;
        Ok(())
    }

    #[test]
    fn dom_events_once_stop_prevent_and_remove() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var node = document.createElement('div');
            document.body.appendChild(node);
            var onceCount = 0;
            node.addEventListener('tick', function () { onceCount++; }, { once: true });
            node.dispatchEvent(new Event('tick'));
            node.dispatchEvent(new Event('tick'));
            node.dispatchEvent(new Event('tick'));

            var order = [];
            var immediate = [];
            document.addEventListener('stop', function (event) {
              order.push('document');
              event.stopPropagation();
            }, true);
            node.addEventListener('stop', function () { order.push('target'); });
            node.dispatchEvent(new Event('stop', { bubbles: true }));

            var stopped = [];
            node.addEventListener('imm', function (event) {
              stopped.push('first');
              event.stopImmediatePropagation();
            });
            node.addEventListener('imm', function () { stopped.push('second'); });
            node.dispatchEvent(new Event('imm'));

            var cancelable = new Event('cancel', { cancelable: true });
            node.addEventListener('cancel', function (event) { event.preventDefault(); });
            var cancelableResult = node.dispatchEvent(cancelable);
            var plainResult = node.dispatchEvent(new Event('cancel'));
            ",
        )?;
        for source in [
            "onceCount === 1",
            "order.join(',') === 'document'",
            "stopped.join(',') === 'first'",
            "cancelableResult === false",
            "cancelable.defaultPrevented === true",
            "plainResult === true",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Duplicate registrations are independent records; one removal leaves
        // the other. Capture is part of the identity.
        eval(
            &mut realm,
            r"
            var count = 0;
            function handler() { count++; }
            var node = document.createElement('div');
            node.addEventListener('dup', handler);
            node.addEventListener('dup', handler);
            node.dispatchEvent(new Event('dup'));
            var afterBoth = count;
            node.removeEventListener('dup', handler);
            node.dispatchEvent(new Event('dup'));
            var afterOneRemoval = count;
            var captureCount = 0;
            function captureHandler() { captureCount++; }
            node.addEventListener('cap', captureHandler, true);
            node.removeEventListener('cap', captureHandler, false);
            node.dispatchEvent(new Event('cap'));
            var stillCapture = captureCount;
            node.removeEventListener('cap', captureHandler, true);
            node.dispatchEvent(new Event('cap'));
            var afterCaptureRemoval = captureCount;
            ",
        )?;
        for source in [
            "afterBoth === 1",
            "afterOneRemoval === 1",
            "stillCapture === 1",
            "afterCaptureRemoval === 1",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_events_legacy_create_event_and_listener_options() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function errorName(fn) { try { fn(); return 'none'; } catch (error) { return error.name; } }
            var legacy = document.createEvent('Event');
            var uninitialized = errorName(function () { document.body.dispatchEvent(legacy); });
            legacy.initEvent('custom', true, true);
            var log = [];
            document.body.addEventListener('custom', function (event) {
              log.push(event.currentTarget === document.body ? 'body' : 'other');
              log.push(event.srcElement === document.body ? 'src' : 'nosrc');
            });
            var legacyResult = document.body.dispatchEvent(legacy);
            var legacyState = legacy.type + ':' + legacy.bubbles + ':' + legacy.cancelable
              + ':' + legacy.defaultPrevented + ':' + legacy.target.localName;

            // A stopped event runs no listener; the dispatch end clears the
            // stop flag so the next dispatch runs normally.
            var stopped = document.createEvent('Event');
            stopped.initEvent('stopped', true, false);
            stopped.stopPropagation();
            var stoppedCalls = 0;
            document.body.addEventListener('stopped', function () { stoppedCalls++; });
            document.body.dispatchEvent(stopped);
            var afterStopCalls = stoppedCalls;
            document.body.dispatchEvent(stopped);

            // window joins a node event's path, capture first and bubble last.
            var windowOrder = [];
            window.addEventListener('window-path', function () { windowOrder.push('c'); }, true);
            document.body.addEventListener('window-path', function () { windowOrder.push('t'); });
            window.addEventListener('window-path', function () { windowOrder.push('b'); });
            document.body.dispatchEvent(new Event('window-path', { bubbles: true }));

            var trustedOwn = Object.getOwnPropertyDescriptor(new Event('x'), 'isTrusted');
            ",
        )?;
        for source in [
            "uninitialized === 'InvalidStateError'",
            "log.join(',') === 'body,src'",
            "legacyResult === true",
            "legacyState === 'custom:true:true:false:body'",
            "afterStopCalls === 0",
            "stoppedCalls === 1",
            "windowOrder.join(',') === 'c,t,b'",
            "typeof trustedOwn.get === 'function'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        eval(
            &mut realm,
            r"
            // `passive` suppresses cancellation, and a wheel listener on the
            // body is passive by default; an explicit `passive: false` keeps
            // `preventDefault` working.
            function passiveProbe(event) { event.preventDefault(); }
            var defaultEvent = new Event('wheel', { cancelable: true });
            document.body.addEventListener('wheel', passiveProbe);
            var defaultReturn = document.body.dispatchEvent(defaultEvent);
            document.body.removeEventListener('wheel', passiveProbe);

            var activeEvent = new Event('wheel', { cancelable: true });
            document.body.addEventListener('wheel', passiveProbe, { passive: false });
            var activeReturn = document.body.dispatchEvent(activeEvent);
            document.body.removeEventListener('wheel', passiveProbe, { passive: false });

            var passiveEvent = new Event('wheel', { cancelable: true });
            document.body.addEventListener('wheel', passiveProbe, { passive: true });
            var passiveReturn = document.body.dispatchEvent(passiveEvent);
            document.body.removeEventListener('wheel', passiveProbe, { passive: true });

            // An AbortSignal removes listeners on abort and never adds to an
            // already-aborted one.
            var controller = new AbortController();
            var count = 0;
            var target = new EventTarget();
            var pathLengths = [];
            target.addEventListener('go', function (event) {
              count++;
              pathLengths.push(event.composedPath().length);
            }, { signal: controller.signal });
            var goEvent = new Event('go');
            target.dispatchEvent(goEvent);
            controller.abort();
            target.dispatchEvent(new Event('go'));
            var abortedCount = count;
            target.addEventListener('go', function () { count++; }, { signal: controller.signal });
            target.dispatchEvent(new Event('go'));
            var afterAbortedAdd = count;
            ",
        )?;
        for source in [
            "defaultReturn === true",
            "defaultEvent.defaultPrevented === false",
            "activeReturn === false",
            "activeEvent.defaultPrevented === true",
            "passiveReturn === true",
            "passiveEvent.defaultPrevented === false",
            "abortedCount === 1",
            "afterAbortedAdd === 1",
            "pathLengths.join(',') === '1'",
            "goEvent.composedPath().length === 0",
            "goEvent.target === target && goEvent.currentTarget === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_events_document_listener_and_isolated_exceptions() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function throwsType(fn) { try { fn(); return false; } catch (error) { return error instanceof TypeError; } }
            var deep = document.createElement('div');
            var leaf = document.createElement('span');
            deep.appendChild(leaf);
            document.body.appendChild(deep);
            var seen = [];
            document.addEventListener('deep', function (event) {
              seen.push((event.target === leaf) + ':' + (event.currentTarget === document));
            });
            var dispatched = leaf.dispatchEvent(new Event('deep', { bubbles: true }));
            var documentSeen = seen.join(',');

            var afterThrow = [];
            leaf.addEventListener('boom', function () { throw new Error('listener'); });
            leaf.addEventListener('boom', function () { afterThrow.push('ran'); });
            var survived = leaf.dispatchEvent(new Event('boom'));

            var badArgument = (function () {
              try { leaf.dispatchEvent({}); return false; }
              catch (error) { return error instanceof TypeError; }
            })();
            var badReceiver = (function () {
              try {
                var dispatch = Object.getPrototypeOf(leaf).dispatchEvent;
                dispatch.call({}, new Event('boom'));
                return false;
              } catch (error) { return error instanceof TypeError; }
            })();

            var innerName = '';
            var reentrant = new Event('reenter');
            leaf.addEventListener('reenter', function (event) {
              try { leaf.dispatchEvent(event); }
              catch (error) { innerName = error.name; }
            });
            leaf.dispatchEvent(reentrant);
            ",
        )?;
        for source in [
            "documentSeen === 'true:true'",
            "dispatched === true",
            "afterThrow.join(',') === 'ran'",
            "survived === true",
            "badArgument",
            "badReceiver",
            "innerName === 'InvalidStateError'",
            "throwsType(function () { leaf.dispatchEvent(); })",
            "throwsType(function () { leaf.addEventListener('x'); })",
            "throwsType(function () { leaf.removeEventListener('x'); })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_event_listeners_survive_major_collection() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var host = document.createElement('div');
             document.body.appendChild(host);
             var calls = 0;
             function listener() { calls++; }
             host.addEventListener('gc', listener);
             var saved = new CustomEvent('gc', { detail: 'kept' });",
        )?;
        realm.collect_major()?;
        eval(
            &mut realm,
            "host.dispatchEvent(saved);
             host.dispatchEvent(new Event('gc'));",
        )?;
        assert_eval(&mut realm, "calls", "2")?;
        assert_eval(&mut realm, "saved.detail", "kept")?;
        Ok(())
    }

    #[test]
    fn window_is_an_event_target() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var identity = window === globalThis && window === self
              && typeof window.addEventListener === 'function'
              && typeof window.removeEventListener === 'function'
              && typeof window.dispatchEvent === 'function';
            var log = [];
            function captureHandler(event) {
              log.push('c:' + event.eventPhase + ':' + (event.target === window)
                + ':' + (event.currentTarget === window)
                + ':' + (event.composedPath()[0] === window));
            }
            window.addEventListener('ping', captureHandler, true);
            window.addEventListener('ping', function (event) {
              log.push('b:' + event.eventPhase + ':' + (event.target === window)
                + ':' + (event.currentTarget === window));
            });
            var event = new Event('ping', { bubbles: true });
            var dispatched = window.dispatchEvent(event);
            var order = log.join(',');
            var after = event.eventPhase + ':' + (event.target === window)
              + ':' + (event.currentTarget === null)
              + ':' + event.composedPath().length;
            ",
        )?;
        assert_eval(&mut realm, "identity", "true")?;
        assert_eval(&mut realm, "dispatched", "true")?;
        assert_eval(&mut realm, "order", "c:2:true:true:true,b:2:true:true")?;
        assert_eval(&mut realm, "after", "0:true:true:0")?;
        Ok(())
    }

    #[test]
    fn window_listener_registration_follows_event_target_rules() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            var calls = 0;
            function handler() { calls++; }
            window.addEventListener('dup', handler);
            window.addEventListener('dup', handler);
            window.dispatchEvent(new Event('dup'));
            var duplicates = calls;

            window.removeEventListener('dup', handler);
            window.dispatchEvent(new Event('dup'));
            var afterRemoval = calls;

            var onceCount = 0;
            window.addEventListener('once', function () { onceCount++; }, { once: true });
            window.dispatchEvent(new Event('once'));
            window.dispatchEvent(new Event('once'));
            var once = onceCount;

            var captureCalls = 0;
            function captureOnly() { captureCalls++; }
            window.addEventListener('capture', captureOnly, true);
            window.removeEventListener('capture', captureOnly);
            window.dispatchEvent(new Event('capture'));
            var captureStillRegistered = captureCalls;
            window.removeEventListener('capture', captureOnly, true);
            window.dispatchEvent(new Event('capture'));
            var captureRemoved = captureCalls;

            var objectCalls = 0;
            var listenerObject = { handleEvent: function (event) {
              objectCalls += event.target === window ? 1 : 0;
            } };
            window.addEventListener('object', listenerObject);
            window.dispatchEvent(new Event('object'));
            var objectHandled = objectCalls;

            var stopped = [];
            window.addEventListener('stop', function (event) {
              stopped.push('first');
              event.stopImmediatePropagation();
            });
            window.addEventListener('stop', function () { stopped.push('second'); });
            window.addEventListener('stop', function () { stopped.push('third'); }, true);
            window.dispatchEvent(new Event('stop'));
            var stopOrder = stopped.join(',');

            var cancelable = new Event('cancel', { cancelable: true });
            window.addEventListener('cancel', function (event) { event.preventDefault(); });
            var canceled = window.dispatchEvent(cancelable);
            var cancelState = cancelable.defaultPrevented;

            var add = window.addEventListener;
            var badReceiver = (function () {
              try { add.call(document.body, 'x', handler); return false; }
              catch (error) { return error instanceof TypeError; }
            })();
            var argumentErrors = [
              throwsType(function () { window.addEventListener('x'); }),
              throwsType(function () { window.removeEventListener('x'); }),
              throwsType(function () { window.dispatchEvent(); }),
              throwsType(function () { add.call({}, 'x', handler); })
            ].join(',');
            ",
        )?;
        for source in [
            "duplicates === 1",
            "afterRemoval === 1",
            "once === 1",
            "captureStillRegistered === 1",
            "captureRemoved === 1",
            "objectHandled === 1",
            "stopOrder === 'third,first'",
            "canceled === false",
            "cancelState === true",
            "badReceiver",
            "argumentErrors === 'true,true,true,true'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn window_event_listeners_survive_major_collection() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var windowCalls = 0;
             window.addEventListener('gcwin', function () { windowCalls++; });",
        )?;
        realm.collect_major()?;
        eval(&mut realm, "window.dispatchEvent(new Event('gcwin'));")?;
        assert_eval(&mut realm, "windowCalls", "1")?;
        Ok(())
    }

    #[test]
    fn dom_tree_mutations_fragments_and_error_shapes() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            var host = document.createElement('div');
            document.body.appendChild(host);
            var a = document.createElement('a');
            var b = document.createElement('b');
            var c = document.createElement('c');
            host.appendChild(a);
            host.insertBefore(b, a);
            var insertedOrder = host.childNodes.length === 2
              && host.firstChild === b && host.lastChild === a;
            var replaced = host.replaceChild(c, a);
            var replacedShape = replaced === a && a.parentNode === null
              && host.childNodes.length === 2
              && host.firstChild === b && host.lastChild === c;
            host.insertBefore(c, null);
            var nullReferenceAppends = host.lastChild === c;
            var appendedAgain = host.appendChild(b);
            var appendReturns = appendedAgain === b && host.firstChild === c;

            c.appendChild(document.createComment('note'));
            var deep = c.cloneNode(true);
            var shallow = c.cloneNode(false);
            var cloneShape = deep !== c && deep.firstChild !== null
              && deep.firstChild !== c.firstChild
              && deep.firstChild.nodeType === 8
              && deep.firstChild.data === 'note'
              && shallow.firstChild === null;
            var cloneIdentity = deep === deep
              && deep.firstChild === deep.firstChild
              && deep.cloneNode(true).firstChild !== deep.firstChild;

            var containsShape = c.contains(c)
              && c.contains(c.firstChild)
              && host.contains(c)
              && !c.contains(a)
              && !c.contains(null);

            b.remove();
            var removeShape = b.parentNode === null && host.childNodes.length === 1;
            host.appendChild(b);
            host.removeChild(b);
            var removedAgain = b.parentNode === null;

            var fragment = document.createDocumentFragment();
            var first = document.createElement('i');
            var second = document.createElement('u');
            fragment.appendChild(first);
            fragment.appendChild(second);
            var fragmentBefore = fragment.childNodes.length;
            host.insertBefore(fragment, c);
            var fragmentShape = fragmentBefore === 2
              && fragment.childNodes.length === 0
              && host.children.length === 3
              && host.children[0] === first
              && host.children[1] === second
              && host.children[2] === c
              && first.parentNode === host;

            var p = document.createElement('p');
            document.body.appendChild(p);
            p.append('x', document.createElement('em'), 'y');
            var appendShape = p.childNodes.length === 3
              && p.firstChild.nodeType === 3
              && p.firstChild.textContent === 'x'
              && p.lastChild.textContent === 'y'
              && p.children.length === 1;
            p.prepend('0');
            var prependShape = p.firstChild.textContent === '0'
              && p.childNodes.length === 4;
            var anchor = p.firstChild;
            p.prepend(anchor);
            var prependSelfStable = p.firstChild === anchor
              && p.childNodes.length === 4;
            p.replaceChildren('only', document.createElement('b'));
            var replaceChildrenShape = p.childNodes.length === 2
              && p.firstChild.textContent === 'only'
              && p.lastChild.nodeName === 'B'
              && p.children.length === 1;
            p.replaceChildren();
            var replaceChildrenEmpty = p.childNodes.length === 0
              && p.hasChildNodes() === false;

            var wrongChild = throwsType(function () { host.insertBefore(a, 1); });
            var wrongNode = throwsType(function () { host.insertBefore(1, c); });
            var missingNode = throwsType(function () { host.insertBefore(); });
            var missingReplaceChild = throwsType(function () { host.replaceChild(c); });
            var wrongContains = throwsType(function () { c.contains(1); });
            var missingContains = throwsType(function () { c.contains(); });
            var wrongDocument = throwsType(function () { document.createDocumentFragment.call({}); });
            var detachedInsert = errorName(function () {
              host.insertBefore(document.createElement('q'), document.createElement('q'));
            });
            var cycle = errorName(function () { c.appendChild(host); });
            ",
        )?;

        for source in [
            "insertedOrder",
            "replacedShape",
            "nullReferenceAppends",
            "appendReturns",
            "cloneShape",
            "cloneIdentity",
            "containsShape",
            "removeShape",
            "removedAgain",
            "fragmentShape",
            "appendShape",
            "prependShape",
            "prependSelfStable",
            "replaceChildrenShape",
            "replaceChildrenEmpty",
            "wrongChild",
            "wrongNode",
            "missingNode",
            "missingReplaceChild",
            "wrongContains",
            "missingContains",
            "wrongDocument",
            "detachedInsert === 'NotFoundError'",
            "cycle === 'HierarchyRequestError'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_comment_doctype_and_node_accessors() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            var shape = typeof document.createDocumentFragment === 'function'
              && typeof document.createComment === 'function'
              && typeof document.createDocumentType === 'function'
              && typeof document.doctype === 'object'
              && document.doctype === null
              && typeof document.body.insertBefore === 'function'
              && typeof document.body.replaceChild === 'function'
              && typeof document.body.cloneNode === 'function'
              && typeof document.body.contains === 'function'
              && typeof document.body.remove === 'function'
              && typeof document.body.hasChildNodes === 'function'
              && typeof document.body.append === 'function'
              && typeof document.body.prepend === 'function'
              && typeof document.body.replaceChildren === 'function'
              && typeof document.body.isConnected === 'boolean'
              && typeof document.body.parentElement === 'object';

            var doctype = document.createDocumentType(
              'html',
              '-//W3C//DTD HTML 4.01//EN',
              'http://www.w3.org/TR/html4/strict.dtd'
            );
            document.insertBefore(doctype, document.documentElement);
            var doctypeShape = document.doctype === doctype
              && doctype.nodeType === 10
              && doctype.nodeName === 'html'
              && doctype.name === 'html'
              && doctype.publicId === '-//W3C//DTD HTML 4.01//EN'
              && doctype.systemId === 'http://www.w3.org/TR/html4/strict.dtd'
              && doctype.textContent === null
              && doctype.parentNode === document;
            doctype.textContent = 'ignored';
            var doctypeImmutable = doctype.textContent === null && doctype.name === 'html';
            var defaultsThrow = errorName(function () {
              document.createDocumentType('html');
            }) === 'TypeError';
            var duplicate = errorName(function () {
              document.insertBefore(
                document.createDocumentType('html', '', ''),
                document.documentElement
              );
            });

            var comment = document.createComment('note');
            document.body.appendChild(comment);
            var commentShape = comment.nodeType === 8
              && comment.nodeName === '#comment'
              && comment.data === 'note'
              && comment.textContent === 'note'
              && comment.parentNode === document.body;
            comment.textContent = 'changed';
            var commentChanged = comment.data === 'changed';
            var shallowClone = comment.cloneNode();
            var cloneShape = shallowClone !== comment
              && shallowClone.nodeType === 8
              && shallowClone.data === 'changed'
              && shallowClone.parentNode === null;

            var host = document.createElement('div');
            document.body.appendChild(host);
            var x = document.createElement('x');
            var y = document.createElement('y');
            host.appendChild(x);
            host.appendChild(document.createComment('gap'));
            host.appendChild(y);
            var accessors = host.childElementCount === 2
              && host.firstElementChild === x
              && host.lastElementChild === y
              && host.children.length === 2
              && host.children[0] === x
              && host.children[1] === y
              && host.firstChild === x
              && host.lastChild === y;
            var siblings = x.nextElementSibling === y
              && y.previousElementSibling === x
              && y.previousSibling.nodeType === 8
              && x.nextSibling.nodeType === 8;
            var parents = y.parentElement === host
              && document.body.parentElement === document.documentElement
              && document.parentElement === null;
            var connected = host.isConnected
              && document.body.isConnected
              && document.isConnected
              && document.createElement('z').isConnected === false;
            var childFlags = host.hasChildNodes()
              && document.createElement('z').hasChildNodes() === false
              && document.createElement('z').childElementCount === 0;
            var wrongData = (function () {
              try {
                var getter = Object.getOwnPropertyDescriptor(
                  Object.getPrototypeOf(comment), 'data'
                ).get;
                return getter.call({});
              } catch (error) { return error instanceof TypeError; }
            })();
            ",
        )?;

        for source in [
            "shape",
            "doctypeShape",
            "doctypeImmutable",
            "defaultsThrow",
            "duplicate === 'HierarchyRequestError'",
            "commentShape",
            "commentChanged",
            "cloneShape",
            "accessors",
            "siblings",
            "parents",
            "connected",
            "childFlags",
            "wrongData",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_selector_queries_scope_order_and_identity() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var app = document.createElement('div');
            app.setAttribute('id', 'app');
            app.setAttribute('class', 'root');
            document.body.appendChild(app);
            var list = document.createElement('section');
            list.setAttribute('id', 'list');
            list.setAttribute('class', 'item');
            list.setAttribute('data-x', '1');
            app.appendChild(list);
            var span = document.createElement('span');
            span.setAttribute('class', 'item leaf');
            list.appendChild(span);
            var em = document.createElement('em');
            app.appendChild(em);
            var first = document.querySelectorAll('.item')[0];
            var scopeKids = app.querySelectorAll(':scope > *');
            var closestCard = span.closest('.root');
            var shape = typeof document.querySelector === 'function'
              && typeof document.querySelectorAll === 'function'
              && typeof document.getElementsByTagName === 'function'
              && typeof document.getElementsByClassName === 'function'
              && typeof app.querySelector === 'function'
              && typeof app.querySelectorAll === 'function'
              && typeof app.getElementsByTagName === 'function'
              && typeof app.getElementsByClassName === 'function'
              && typeof app.matches === 'function'
              && typeof app.closest === 'function'
              && typeof app.getElementById === 'function';
            ",
        )?;
        for source in [
            "shape",
            "first === list",
            "document.querySelectorAll('.item').length === 2",
            "document.querySelectorAll('div span')[0] === span",
            "document.querySelector('div span') === span",
            "document.querySelector('#missing') === null",
            // An Element query never returns the scope element itself…
            "app.querySelectorAll('div').length === 0",
            // …but `:scope` still names it inside a larger selector.
            "app.querySelector(':scope') === null",
            "scopeKids.length === 2 && scopeKids[0] === list && scopeKids[1] === em",
            "app.querySelector(':scope > em') === em",
            "app.getElementById('list') === list",
            "span.getElementById('list') === null",
            "closestCard === app",
            "span.closest('.item') === span",
            "span.closest(':scope') === span",
            "span.closest('body') === document.body",
            "em.closest('.missing') === null",
            "span.matches('.item.leaf') === true",
            "span.matches('.item.leaf[data-x]') === false",
            "list.matches('[data-x=\"1\"]') === true",
            "app.getElementsByTagName('*').length === 3",
            "document.getElementsByTagName('SPAN').length === 1",
            "document.getElementsByTagName('span')[0] === span",
            "document.getElementsByClassName('item').length === 2",
            "document.getElementsByClassName('item leaf')[0] === span",
            "document.getElementsByClassName('item missing').length === 0",
            "app.getElementsByClassName('leaf').length === 1",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_selector_errors_are_syntax_and_type_errors() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var text = document.createTextNode('x');
             function errorName(fn) {
               try { fn(); return 'none'; } catch (error) { return error.name; }
             }
             function throwsType(fn) {
               try { fn(); return false; } catch (error) { return error instanceof TypeError; }
             }",
        )?;
        for source in [
            "errorName(function () { document.querySelectorAll('div['); }) === 'SyntaxError'",
            "errorName(function () { document.querySelector(''); }) === 'SyntaxError'",
            "errorName(function () { document.body.matches('div['); }) === 'SyntaxError'",
            "errorName(function () { document.body.closest('>'); }) === 'SyntaxError'",
            "errorName(function () { document.getElementsByClassName; document.querySelectorAll('div:unknown'); }) === 'SyntaxError'",
            // Query receivers must be ParentNode; element-only members must be Elements.
            "throwsType(function () { document.querySelector.call(text, 'div'); })",
            "throwsType(function () { document.querySelectorAll.call(text, 'div'); })",
            "throwsType(function () { document.getElementsByTagName.call(text, '*'); })",
            "throwsType(function () { document.getElementsByClassName.call(text, 'x'); })",
            // Fragments are ParentNode but not Document or Element.
            "throwsType(function () {
               document.getElementsByTagName.call(document.createDocumentFragment(), '*');
             })",
            "throwsType(function () { document.body.matches.call(document, 'div'); })",
            "throwsType(function () { document.body.closest.call(text, 'div'); })",
            "throwsType(function () { document.body.getElementById.call(text, 'x'); })",
            "document.body.matches('body') === true",
            // DocumentFragment is a ParentNode, so queries are valid on it.
            "(function () {
               var fragment = document.createDocumentFragment();
               fragment.appendChild(document.createElement('i'));
               return fragment.querySelector('i') !== null
                 && fragment.querySelectorAll('*').length === 1
                 && fragment.matches === undefined;
             })()",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// Web IDL interface objects and the `NodeList`/`HTMLCollection` shapes the
    /// bridge hands to script.
    ///
    /// Spec: WHATWG Web IDL §3.7.1 (interface objects, illegal constructors),
    /// WHATWG DOM §4.4 (`Node`), §4.5 (`Document`), §4.6 (`Element`), §4.8
    /// (`NodeList`), §4.9 (`HTMLCollection`), §4.10 (`CharacterData`), §4.13
    /// (`DocumentType`) and WHATWG HTML §4.4 (`HTMLElement`).
    #[test]
    fn dom_interface_objects_and_collection_shapes() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r#"
            var div = document.createElement('div');
            document.body.appendChild(div);
            div.innerHTML = '<span class="x">a</span><i class="x">b</i>';
            var span = div.firstChild;
            var list = div.querySelectorAll('.x');
            var tags = document.getElementsByTagName('div');
            var kids = div.childNodes;
            var elems = div.children;
            var text = document.createTextNode('t');
            var comment = document.createComment('c');
            var fragment = document.createDocumentFragment();
            var doctype = document.createDocumentType('html', '', '');
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            function errorMessage(fn) {
              try { fn(); return 'none'; } catch (error) { return error.message; }
            }
            var foreachSeen = [];
            list.forEach(function (node, index, collection) {
              foreachSeen.push(index + ':' + (node === list[index]) + ':' + (collection === list));
            });
            "#,
        )?;

        for source in [
            // Interface objects exist and are functions.
            "typeof Node === 'function'",
            "typeof Document === 'function'",
            "typeof DocumentFragment === 'function'",
            "typeof Element === 'function'",
            "typeof CharacterData === 'function'",
            "typeof Text === 'function'",
            "typeof Comment === 'function'",
            "typeof DocumentType === 'function'",
            "typeof HTMLElement === 'function'",
            "typeof HTMLDivElement === 'function'",
            "typeof HTMLSpanElement === 'function'",
            "typeof HTMLUnknownElement === 'function'",
            "typeof NodeList === 'function'",
            "typeof HTMLCollection === 'function'",
            // Instances and the prototype chains.
            "document instanceof Document",
            "document instanceof Node",
            "document.documentElement instanceof Element",
            "document.documentElement instanceof HTMLElement",
            "document.body instanceof HTMLElement",
            "div instanceof HTMLDivElement",
            "div instanceof HTMLElement",
            "div instanceof Element",
            "div instanceof Node",
            "span instanceof HTMLSpanElement",
            "text instanceof Text",
            "text instanceof CharacterData",
            "text instanceof Node",
            "comment instanceof Comment",
            "comment instanceof CharacterData",
            "comment instanceof Node",
            "fragment instanceof DocumentFragment",
            "fragment instanceof Node",
            // The three Web IDL constructors create detached nodes in the
            // current document (WHATWG DOM §4.11, §4.12, §4.14).
            "new DocumentFragment() instanceof DocumentFragment",
            "new Text('x') instanceof Text",
            "new Comment('x') instanceof Comment",
            "doctype instanceof DocumentType",
            "doctype instanceof Node",
            "Object.getPrototypeOf(HTMLElement.prototype) === Element.prototype",
            "Object.getPrototypeOf(HTMLDivElement.prototype) === HTMLElement.prototype",
            "Object.getPrototypeOf(HTMLSpanElement.prototype) === HTMLElement.prototype",
            "Object.getPrototypeOf(HTMLUnknownElement.prototype) === HTMLElement.prototype",
            "Object.getPrototypeOf(Element.prototype) === Node.prototype",
            "Object.getPrototypeOf(CharacterData.prototype) === Node.prototype",
            "Object.getPrototypeOf(Text.prototype) === CharacterData.prototype",
            "Object.getPrototypeOf(Comment.prototype) === CharacterData.prototype",
            "Object.getPrototypeOf(Document.prototype) === Node.prototype",
            "Object.getPrototypeOf(DocumentFragment.prototype) === Node.prototype",
            "Object.getPrototypeOf(DocumentType.prototype) === Node.prototype",
            "Object.getPrototypeOf(HTMLDivElement) === HTMLElement",
            "Object.getPrototypeOf(NodeList.prototype) === Object.prototype",
            "Node.prototype.constructor === Node",
            "Element.prototype.constructor === Element",
            "HTMLElement.prototype.constructor === HTMLElement",
            "HTMLDivElement.prototype.constructor === HTMLDivElement",
            "Text.prototype.constructor === Text",
            "Comment.prototype.constructor === Comment",
            "Document.prototype.constructor === Document",
            "DocumentType.prototype.constructor === DocumentType",
            "NodeList.prototype.constructor === NodeList",
            "HTMLCollection.prototype.constructor === HTMLCollection",
            // Web IDL §3.7.1 attributes: `prototype` is non-writable,
            // non-enumerable, non-configurable.
            "Object.getOwnPropertyDescriptor(Node, 'prototype').writable === false",
            "Object.getOwnPropertyDescriptor(Node, 'prototype').enumerable === false",
            "Object.getOwnPropertyDescriptor(Node, 'prototype').configurable === false",
            "Object.getOwnPropertyDescriptor(Document, 'prototype').writable === false",
            "Object.getOwnPropertyDescriptor(NodeList, 'prototype').value === NodeList.prototype",
            // Calling a host-only interface object is illegal; `Document` alone
            // is constructible (WHATWG DOM §4.5 `new Document()` creates an XML
            // document with no browsing context).
            "throwsType(function () { Node(); })",
            "throwsType(function () { new Node(); })",
            "throwsType(function () { Document(); })",
            "new Document() instanceof Document",
            "throwsType(function () { Element(); })",
            "throwsType(function () { new Element(); })",
            "throwsType(function () { CharacterData(); })",
            "throwsType(function () { new CharacterData(); })",
            "throwsType(function () { DocumentType(); })",
            "throwsType(function () { new DocumentType(); })",
            "throwsType(function () { HTMLElement(); })",
            "throwsType(function () { new HTMLDivElement(); })",
            "throwsType(function () { new NodeList(); })",
            "throwsType(function () { new HTMLCollection(); })",
            "errorMessage(function () { Node(); }) === 'Illegal constructor'",
            "errorMessage(function () { new XMLDocument(); }) === 'Illegal constructor'",
            "errorMessage(function () { new HTMLDivElement(); }) === 'Illegal constructor'", // `querySelectorAll` is a NodeList, not an Array.
            "list instanceof NodeList",
            "list instanceof NodeList && !(list instanceof HTMLCollection)",
            "Array.isArray(list) === false",
            "list.length === 2",
            "list[0] === span",
            "list[1] === span.nextSibling",
            "list.item(0) === span",
            "list.item(1) === span.nextSibling",
            "list.item(2) === null",
            "list.item(-1) === null",
            "list[5] === undefined",
            "Object.keys(list).join(',') === '0,1'",
            "list.hasOwnProperty('0') === true",
            "foreachSeen.join(',') === '0:true:true,1:true:true'",
            "typeof list.forEach === 'function'",
            "typeof list.values === 'function'",
            "typeof list.keys === 'function'",
            "typeof list.entries === 'function'",
            "typeof NodeList.prototype.item === 'function'",
            "typeof Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get === 'function'",
            "[...list][0] === span && [...list].length === 2",
            "list.values().next().value === span",
            "list.keys().next().value === 0",
            "list.entries().next().value[0] === 0 && list.entries().next().value[1] === span",
            // `getElementsBy*` and `children` are HTMLCollections.
            "tags instanceof HTMLCollection",
            "tags instanceof HTMLCollection && !(tags instanceof NodeList)",
            "Array.isArray(tags) === false",
            "tags[0] === div",
            "tags.item(0) === div",
            "tags.item(99) === null",
            "typeof HTMLCollection.prototype.item === 'function'",
            "typeof HTMLCollection.prototype.namedItem === 'function'",
            "HTMLCollection.prototype.namedItem.call(tags, 'anything') === null",
            "typeof Object.getOwnPropertyDescriptor(HTMLCollection.prototype, 'length').get === 'function'",
            "elems instanceof HTMLCollection",
            "elems.length === 2",
            "elems[0] === span",
            "elems.item(1) === span.nextSibling",
            "document.body.children instanceof HTMLCollection",
            "document.children instanceof HTMLCollection",
            // `childNodes` is a live NodeList.
            "kids instanceof NodeList",
            "Array.isArray(kids) === false",
            "kids.length === 2",
            "kids[0] === span",
            "kids.item(1) === span.nextSibling",
            "document.childNodes instanceof NodeList",
            // Wrapper identity survives the collection copy.
            "list[0] === div.querySelector('.x')",
            "document.querySelectorAll('.x')[0] === span",
            "div.querySelectorAll('.x').item(1) === span.nextSibling",
            // Membership requires the collection brand, not just its prototype.
            "throwsType(function () { NodeList.prototype.item.call({}, 0); })",
            "throwsType(function () { NodeList.prototype.item.call(span, 0); })",
            "throwsType(function () {
               var length = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get;
               length.call({});
             })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// Live `childNodes`/`children`/`getElementsBy*`: the collection re-reads
    /// the host on `length`, `item`, indexed reads, named lookup, and iteration,
    /// while `querySelectorAll` stays a static snapshot.
    ///
    /// Spec: WHATWG DOM §4.2.6 (`ParentNode` queries), §4.4
    /// (`Node.childNodes`), §4.8 (`NodeList`), §4.9 (`HTMLCollection`), and
    /// WHATWG Web IDL §3.7.4–§3.7.5 (iterable declarations).
    #[test]
    fn dom_collections_are_live() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var host = document.body;
            var a = document.createElement('p');
            a.setAttribute('id', 'a');
            a.setAttribute('class', 'x');
            host.appendChild(a);
            var b = document.createElement('p');
            b.setAttribute('name', 'bee');
            b.setAttribute('class', 'x');
            var kids = host.childNodes;
            var elems = host.children;
            var tags = document.getElementsByTagName('p');
            var classes = document.getElementsByClassName('x');
            var snapshot = document.querySelectorAll('p');
            var sameChildNodes = host.childNodes === kids;
            var sameChildren = host.children === elems;
            host.appendChild(b);
            host.appendChild(document.createTextNode('t'));
            var afterGrow = [kids.length, elems.length, tags.length, classes.length, snapshot.length].join(',');
            var secondKid = kids[1];
            var secondItem = kids.item(1);
            var secondTag = tags[1];
            var byId = elems.namedItem('a');
            var byName = elems.namedItem('bee');
            var noName = elems.namedItem('nope');
            var emptyName = elems.namedItem('');
            a.setAttribute('class', 'y');
            var afterReclass = [classes.length, document.getElementsByClassName('y').length].join(',');
            host.removeChild(b);
            host.removeChild(host.lastChild);
            var afterShrink = [kids.length, elems.length, tags.length, classes.length, snapshot.length].join(',');
            var missingItem = kids.item(1) === null;
            var missingIndex = kids[2] === undefined;
            var missingTag = tags[1] === undefined;
            var liveOwnKeys = Object.keys(kids).join(',');
            var liveHasZero = kids.hasOwnProperty(0);
            var liveHasTwo = kids.hasOwnProperty(2);
            var liveInZero = 0 in kids;
            var liveInTwo = 2 in kids;
            var liveIndexDesc = Object.getOwnPropertyDescriptor(kids, 0);
            var freshSnapshot = document.querySelectorAll('p').length;
            var iterated = [];
            kids.forEach(function (node, index, list) {
              iterated.push(index + ':' + (node === list[index]) + ':' + (list === kids));
            });
            var spread = [...elems];
            var c = document.createElement('p');
            host.appendChild(c);
            var afterGrowAgain = [tags.length, kids.length, elems.length].join(',');
            var d = document.createElement('p');
            d.setAttribute('name', 'a');
            host.insertBefore(d, a);
            var idBeatsName = elems.namedItem('a');
            ",
        )?;
        for source in [
            // `childNodes` and `children` are `[SameObject]`.
            "sameChildNodes && sameChildren",
            "kids !== elems",
            // Every live collection saw the appends; the `querySelectorAll`
            // snapshot did not.
            "afterGrow === '3,2,2,2,1'",
            "secondKid === b && secondItem === b && secondTag === b",
            // Named lookup: ID first, then the `name` attribute, never "".
            "byId === a && byName === b",
            "noName === null && emptyName === null",
            // A class mutation is reflected without re-querying.
            "afterReclass === '1,1'",
            // Removals shrink every live collection.
            "afterShrink === '1,1,1,0,1'",
            "missingItem && missingIndex && missingTag",
            // Web IDL own-property view of the supported indices.
            "liveOwnKeys === '0'",
            "liveHasZero && !liveHasTwo",
            "liveInZero && !liveInTwo",
            "liveIndexDesc.value === a",
            "liveIndexDesc.writable === false && liveIndexDesc.enumerable === true",
            // Iteration reads the current members, and the indexed getter backs
            // the callback's `list[index]` read.
            "iterated.join(',') === '0:true:true'",
            "spread.length === 1 && spread[0] === a",
            // The static `querySelectorAll` snapshot is unchanged by mutation.
            "snapshot.length === 1 && snapshot[0] === a",
            "freshSnapshot === 1",
            // Growth after a shrink is still live.
            "afterGrowAgain === '2,2,2'",
            // An earlier `name` match does not outrank a later ID match.
            "idBeatsName === a",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// `new DocumentFragment()`/`Text()`/`Comment()` and every `CharacterData`
    /// member, including UTF-16 offsets and the Web IDL `unsigned long` wrap.
    ///
    /// Spec: WHATWG DOM §4.10 (CharacterData), §4.11 (Text), §4.12
    /// (DocumentFragment), §4.14 (Comment) and WHATWG Web IDL §3.2.7.
    #[test]
    fn dom_character_data_members_and_constructors() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var fragment = new DocumentFragment();
            var text = new Text('test');
            var comment = new Comment('note');
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            ",
        )?;

        for source in [
            // The three constructible interfaces create detached nodes in the
            // current document; the rest stay host-only.
            "fragment instanceof DocumentFragment && fragment.parentNode === null",
            "new DocumentFragment().ownerDocument === document",
            "text instanceof Text && text instanceof CharacterData",
            "text.ownerDocument === document && text.parentNode === null",
            "comment instanceof Comment && comment.data === 'note'",
            "new Text().data === '' && new Comment().data === ''",
            "new Text(undefined).data === ''",
            "new Text(null).data === 'null'",
            "new Text(42).data === '42'",
            "throwsType(function () { Text('x'); })",
            "throwsType(function () { DocumentFragment(); })",
            "throwsType(function () { new Node(); })",
            "throwsType(function () { new Element(); })",
            "throwsType(function () { new CharacterData(); })",
            "throwsType(function () { new DocumentType(); })",
            "throwsType(function () { new XMLDocument(); })",
            "throwsType(function () { new HTMLElement(); })",
            "throwsType(function () { new HTMLDivElement(); })",
            // data and length, including `[LegacyNullToEmptyString]`.
            "text.data === 'test' && text.length === 4",
            "(text.data = null, text.data === '' && text.length === 0)",
            "(text.data = undefined, text.data === 'undefined' && text.length === 9)",
            "(text.data = 0, text.data === '0' && text.length === 1)",
            "(text.data = '\\u{1F320}x', text.length === 3)",
            // UTF-16 code units: one astral character is two units.
            "(text.data = '\\u{1F320}', text.substringData(1, 1) === '\\uDF20')",
            // appendData/insertData/deleteData/replaceData/substringData.
            "(text.data = 'test', text.appendData('bar'), text.data === 'testbar')",
            "(text.data = 'test', text.insertData(2, 'XY'), text.data === 'teXYst')",
            "(text.data = 'test', text.deleteData(1, 2), text.data === 'tt')",
            "(text.data = 'test', text.replaceData(1, 2, 'AB'), text.data === 'tABt')",
            "(text.data = 'test', text.substringData(1, 2) === 'es')",
            "(text.data = 'test', text.substringData(2, 20) === 'st')",
            "(text.data = 'test', text.substringData(4, 0) === '')",
            // Web IDL `unsigned long`: a negative count wraps to 2^32-1 and
            // therefore runs to the end of the data.
            "(text.data = 'test', text.substringData(0, -1) === 'test')",
            "(text.data = 'test', text.deleteData(0, -1), text.data === '')",
            "(text.data = 'test', text.replaceData(2, -1, 'yo'), text.data === 'teyo')",
            // Out-of-range and missing arguments.
            "errorName(function () { text.substringData(5, 0); }) === 'IndexSizeError'",
            "errorName(function () { text.insertData(5, 'x'); }) === 'IndexSizeError'",
            "errorName(function () { text.deleteData(-1, 0); }) === 'IndexSizeError'",
            "errorName(function () { text.replaceData(-1, 0, ''); }) === 'IndexSizeError'",
            "throwsType(function () { text.appendData(); })",
            "throwsType(function () { text.substringData(0); })",
            "throwsType(function () { text.insertData(0); })",
            // Only CharacterData receivers have the members.
            "throwsType(function () {
               CharacterData.prototype.appendData.call(document.createElement('div'), 'x');
             })",
            "throwsType(function () {
               Object.getOwnPropertyDescriptor(CharacterData.prototype, 'data').get.call(document);
             })",
            "errorName(function () {
               CharacterData.prototype.substringData.call(new Comment('x'), 9, 0);
             }) === 'IndexSizeError'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// `Text.splitText()` and `Node.normalize()` over the bridge.
    ///
    /// Spec: WHATWG DOM §4.11 (split a `Text` node) and §4.4 (`normalize()`).
    /// The test host mirrors `ae-dom`'s live range steps, so a registered range
    /// must follow the split and the merge instead of staying a snapshot.
    #[test]
    fn dom_split_text_and_normalize() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var parent = document.createElement('div');
            document.body.appendChild(parent);
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            ",
        )?;

        for source in [
            // `splitText` is a `Text` member with Web IDL's required argument.
            "typeof new Comment('x').splitText === 'undefined'",
            "typeof Object.getOwnPropertyDescriptor(Text.prototype, 'splitText').value === 'function'",
            "throwsType(function () { Text.prototype.splitText.call(new Comment('x'), 0); })",
            "throwsType(function () { Text.prototype.splitText.call(document.createElement('div'), 0); })",
            "throwsType(function () { new Text('abc').splitText(); })",
            "errorName(function () { new Text('abc').splitText(4); }) === 'IndexSizeError'",
            // The split keeps the head, returns the tail, and a detached node
            // still splits (§4.11 step 7 guards only the insertion).
            "(function () { var text = new Text('abcdef'); var tail = text.splitText(2);\
               return text.data === 'ab' && tail.data === 'cdef' &&\
                 tail.parentNode === null && tail instanceof Text; })()",
            // A linked split inserts the tail after the original and moves a
            // range point that sat past the split offset.
            "(function () { var text = new Text('abcdef'); parent.appendChild(text);\
               var range = document.createRange();\
               range.setStart(text, 4); range.setEnd(text, 5);\
               var tail = text.splitText(3);\
               return text.data === 'abc' && tail.data === 'def' &&\
                 text.nextSibling === tail && tail.previousSibling === text &&\
                 range.startContainer === tail && range.startOffset === 1 &&\
                 range.endContainer === tail && range.endOffset === 2; })()",
            // A parent-index point at the insertion slot advances by one.
            "(function () { parent.textContent = ''; var head = new Text('xy');\
               parent.appendChild(head); var slot = document.createRange();\
               slot.setStart(parent, 1); slot.setEnd(parent, 1);\
               var tail = head.splitText(1);\
               return slot.startContainer === parent && slot.startOffset === 2 &&\
                 tail.parentNode === parent && parent.childNodes.length === 2; })()",
            // normalize() drops the empty text and merges the rest.
            "(function () { parent.textContent = ''; parent.appendChild(new Text(''));\
               parent.appendChild(new Text('ab')); parent.appendChild(new Text('cd'));\
               parent.normalize();\
               return parent.childNodes.length === 1 && parent.firstChild.data === 'abcd'; })()",
            // A live range that spans merged nodes keeps its position.
            "(function () { parent.textContent = '';\
               parent.appendChild(new Text('A')); parent.appendChild(new Text('BB'));\
               parent.appendChild(new Text('CCC')); parent.appendChild(new Text('DDDD'));\
               var span = document.createRange();\
               span.setStart(parent.childNodes[0], 0);\
               span.setEnd(parent.childNodes[3], 4);\
               parent.normalize();\
               return span.startContainer === parent.firstChild && span.startOffset === 0 &&\
                 span.endContainer === parent.firstChild && span.endOffset === 10; })()",
            // A parent-index point inside the run becomes an offset in the
            // merged node (§4.4 step 6.3).
            "(function () { parent.textContent = '';\
               parent.appendChild(document.createElement('span'));\
               parent.appendChild(new Text('A')); parent.appendChild(new Text('BB'));\
               parent.appendChild(new Text('CCC')); parent.appendChild(new Text('DDDD'));\
               parent.appendChild(document.createElement('span'));\
               var indices = document.createRange();\
               indices.setStart(parent, 3); indices.setEnd(parent, 4);\
               parent.normalize();\
               return indices.startContainer === parent.childNodes[1] &&\
                 indices.startOffset === 3 && indices.endContainer === parent.childNodes[1] &&\
                 indices.endOffset === 6; })()",
            // normalize() is a Node member, so every wrapper has it.
            "typeof document.normalize === 'function' && typeof new Comment('x').normalize === 'function'",
            "document.normalize() === undefined && parent.normalize() === undefined",
            // A comment breaks a text run and is never merged.
            "(function () { parent.textContent = ''; parent.appendChild(new Text('a'));\
               parent.appendChild(new Comment('-')); parent.appendChild(new Text('b'));\
               parent.normalize();\
               return parent.childNodes.length === 3 && parent.childNodes[0].data === 'a' &&\
                 parent.childNodes[2].data === 'b'; })()",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// `ChildNode.before`/`after`/`replaceWith` ordering, string conversion, and
    /// fragment movement.
    ///
    /// Spec: WHATWG DOM §4.2.4 and §4.4 ("converting nodes into a node").
    #[test]
    fn dom_child_node_before_after_replace_with() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function build(names) {
              var parent = document.createElement('div');
              for (var i = 0; i < names.length; i++) {
                parent.appendChild(document.createElement(names[i]));
              }
              return parent;
            }
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            ",
        )?;

        for source in [
            // before: no arguments is a no-op; strings become Text nodes.
            "(function () { var p = build(['a']); p.firstChild.before(); return p.innerHTML === '<a></a>'; })()",
            "(function () { var p = build(['a']); p.firstChild.before('x'); return p.innerHTML === 'x<a></a>'; })()",
            "(function () { var p = build(['a']); p.firstChild.before(null); return p.innerHTML === 'null<a></a>'; })()",
            "(function () { var p = build(['a']); p.firstChild.before('x', 'y'); return p.innerHTML === 'xy<a></a>'; })()",
            // A node without a parent ignores before/after/replaceWith.
            "(function () { var d = document.createElement('div'); d.before('x'); d.after('y'); d.replaceWith('z'); return d.parentNode === null; })()",
            // Sibling arguments are excluded from the viable sibling.
            "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[2], p.childNodes[0]); return p.innerHTML === '<c></c><a></a><b></b>'; })()",
            "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[0]); return p.innerHTML === '<a></a><b></b><c></c>'; })()",
            "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].before(p.childNodes[2], 'x'); return p.innerHTML === '<a></a><c></c>x<b></b>'; })()",
            // A fragment argument moves its children, in order.
            "(function () { var p = build(['a']); var f = document.createDocumentFragment(); f.appendChild(document.createElement('x')); f.appendChild(document.createElement('y')); p.firstChild.before(f, 'z'); return p.innerHTML === '<x></x><y></y>z<a></a>'; })()",
            // after: text, elements, and the end of the list.
            "(function () { var p = build(['a', 'b']); p.firstChild.after('x', 'y'); return p.innerHTML === '<a></a>xy<b></b>'; })()",
            "(function () { var p = build(['a']); p.firstChild.after('x'); return p.innerHTML === '<a></a>x'; })()",
            "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].after(p.firstChild); return p.innerHTML === '<b></b><a></a><c></c>'; })()",
            // replaceWith: strings, multiple nodes, self, and nothing.
            "(function () { var p = build(['a', 'b', 'c']); p.childNodes[1].replaceWith('x', 'y'); return p.innerHTML === '<a></a>xy<c></c>'; })()",
            "(function () { var p = build(['a', 'b']); p.firstChild.replaceWith(p.firstChild); return p.innerHTML === '<a></a><b></b>'; })()",
            "(function () { var p = build(['a', 'b']); p.firstChild.replaceWith(); return p.innerHTML === '<b></b>'; })()",
            "(function () { var p = build(['a']); var f = document.createDocumentFragment(); f.appendChild(document.createElement('x')); p.firstChild.replaceWith(f); return p.innerHTML === '<x></x>'; })()",
            // Text and Comment are ChildNode too.
            "(function () { var p = build(['a']); var t = document.createTextNode('t'); p.appendChild(t); t.before('x'); return p.innerHTML === '<a></a>xt'; })()",
            "(function () { var p = build(['a']); var c = document.createComment('c'); p.appendChild(c); c.after('x'); return p.innerHTML === '<a></a><!--c-->x'; })()",
            // A document root is not a ChildNode receiver for these members.
            "throwsType(function () { Element.prototype.before.call(document, 'x'); })",
            "throwsType(function () { CharacterData.prototype.after.call(document, 'x'); })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// `Element.classList` as a live, identity-stable `DOMTokenList`.
    ///
    /// Spec: WHATWG DOM §4.6 (`classList` is `[SameObject, PutForwards=value]`)
    /// and §7.1 (token list algorithms and error names).
    #[test]
    fn dom_class_list_is_a_live_token_list() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var element = document.createElement('div');
            var list = element.classList;
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            function seen(list) {
              var out = [];
              list.forEach(function (token, index, self) {
                out.push(index + ':' + token + ':' + (self === list));
              });
              return out.join(',');
            }
            ",
        )?;

        for source in [
            "list instanceof DOMTokenList",
            "element.classList === list",
            "list.length === 0 && list.value === '' && list.toString() === ''",
            // Reflection in both directions.
            "(element.setAttribute('class', '  a  a b  '), list.length === 2 && list[0] === 'a' && list.item(1) === 'b')",
            "(list.value === '  a  a b  ')",
            "(list.add('c'), element.getAttribute('class') === 'a b c')",
            "(list.remove('a'), element.getAttribute('class') === 'b c')",
            "(list.remove('b', 'c'), element.getAttribute('class') === '')",
            "(list.length === 0 && element.hasAttribute('class') === true)",
            "(element.removeAttribute('class'), list.length === 0 && list.value === '')",
            // add is idempotent and runs the update steps.
            "(element.setAttribute('class', 'a a a  b'), list.add('a'), element.getAttribute('class') === 'a b')",
            "(element.setAttribute('class', ''), list.add('a', 'a'), element.getAttribute('class') === 'a')",
            // item and the indexed getter.
            "(element.setAttribute('class', 'x y'), list.item(0) === 'x' && list.item(1) === 'y' && list.item(2) === null)",
            "(element.setAttribute('class', 'x y'), list[0] === 'x' && list[1] === 'y' && list[2] === undefined)",
            "(list.item(-1) === null && list[-1] === undefined && list.item(0xffffffff) === null)",
            // contains does not validate its token.
            "(element.setAttribute('class', 'a b'), list.contains('a') === true && list.contains('') === false && list.contains('a ') === false)",
            // toggle, including the three-state force.
            "(element.setAttribute('class', 'a'), list.toggle('a') === false && element.getAttribute('class') === '')",
            "(element.setAttribute('class', 'a'), list.toggle('b') === true && element.getAttribute('class') === 'a b')",
            "(element.setAttribute('class', 'a a a'), list.toggle('a', true) === true && element.getAttribute('class') === 'a a a')",
            "(element.setAttribute('class', 'a'), list.toggle('b', false) === false && element.getAttribute('class') === 'a')",
            "(element.setAttribute('class', 'a'), list.toggle('b', null) === false && element.getAttribute('class') === 'a')",
            // replace: membership first, then the Infra "replace within" order.
            "(element.setAttribute('class', 'a b c'), list.replace('c', 'a') === true && element.getAttribute('class') === 'a b')",
            "(element.setAttribute('class', 'c b a'), list.replace('c', 'a') === true && element.getAttribute('class') === 'a b')",
            "(element.setAttribute('class', 'a b'), list.replace('c', 'a') === false && element.getAttribute('class') === 'a b')",
            "(element.setAttribute('class', 'a a a  b'), list.replace('a', 'a') === true && element.getAttribute('class') === 'a b')",
            // value writes the attribute verbatim.
            "(list.value = '  m  n ', element.getAttribute('class') === '  m  n ' && list.length === 2)",
            // PutForwards=value: assigning to classList writes the class attribute.
            "(element.classList = 'p q', element.getAttribute('class') === 'p q' && element.classList === list)",
            // Iteration is live over the current tokens.
            "(element.setAttribute('class', 'k1 k2'), seen(list) === '0:k1:true,1:k2:true')",
            "(element.setAttribute('class', 'k1 k2'), [...list].join(',') === 'k1,k2')",
            "(element.setAttribute('class', 'k1 k2'), list.keys().next().value === 0 && list.entries().next().value[1] === 'k1')",
            // Token validation: empty is SyntaxError, ASCII whitespace is
            // InvalidCharacterError, and no mutation happens on throw.
            "(element.setAttribute('class', 'a'), errorName(function () { list.add(''); }) === 'SyntaxError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.add('b c'); }) === 'InvalidCharacterError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.remove('\\t'); }) === 'InvalidCharacterError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.toggle(' '); }) === 'InvalidCharacterError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.replace('', 'b'); }) === 'SyntaxError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.replace('a', ''); }) === 'SyntaxError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.replace(' ', ''); }) === 'SyntaxError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.replace('a', 'b c'); }) === 'InvalidCharacterError')",
            "(element.setAttribute('class', 'a'), errorName(function () { list.add('x', ' '); }) === 'InvalidCharacterError' && element.getAttribute('class') === 'a')",
            // One wrapper per element and none for a non-element receiver.
            "document.createElement('div').classList !== list",
            "throwsType(function () { list.add.call(element, 'x'); })",
            "throwsType(function () { Object.getOwnPropertyDescriptor(Element.prototype, 'classList').get.call(new Text('x')); })",
            "throwsType(function () { new DOMTokenList(); })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// `document.implementation`, `Element.hasAttributes`, `insertAdjacent*`, and
    /// `DocumentFragment.getElementById`.
    ///
    /// Spec: WHATWG DOM §4.7 (DOMImplementation), §4.6 (`hasAttributes`,
    /// `insertAdjacentElement`/`Text`), DOM Parsing (`insertAdjacentHTML`), and
    /// §4.2.5 (`NonElementParentNode.getElementById`).
    #[test]
    fn dom_implementation_insert_adjacent_and_fragment_lookup() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var implementation = document.implementation;
            function errorName(fn) {
              try { fn(); return 'none'; } catch (error) { return error.name; }
            }
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            function build(names) {
              var parent = document.createElement('div');
              for (var i = 0; i < names.length; i++) {
                parent.appendChild(document.createElement(names[i]));
              }
              return parent;
            }
            function wrap(parent) {
              var host = document.createElement('div');
              host.appendChild(parent);
              return host;
            }
            ",
        )?;

        for source in [
            // DOMImplementation identity and legacy hasFeature.
            "implementation === document.implementation",
            "implementation instanceof DOMImplementation",
            "implementation.hasFeature() === true",
            "implementation.hasFeature('Core', '2.0') === true",
            "implementation.hasFeature('Anything', 'nonsense') === true",
            "typeof implementation.createDocumentType === 'function'",
            // createDocumentType builds a detached doctype through the host.
            "(function () {
               var doctype = implementation.createDocumentType('html', 'pub', 'sys');
               return doctype instanceof DocumentType && doctype.name === 'html'
                 && doctype.publicId === 'pub' && doctype.systemId === 'sys'
                 && doctype.ownerDocument === document;
             })()",
            "throwsType(function () { implementation.createDocumentType('html'); })",
            "throwsType(function () { implementation.createDocumentType(); })",
            // Multi-document factories are not supported, and required
            // arguments are still checked first.
            "errorName(function () { implementation.createDocument('http://www.w3.org/1999/xhtml', 'html'); }) === 'NotSupportedError'",
            "errorName(function () { implementation.createHTMLDocument('title'); }) === 'NotSupportedError'",
            "throwsType(function () { implementation.createDocument(); })",
            // Brands and illegal construction.
            "throwsType(function () { new DOMImplementation(); })",
            "throwsType(function () { implementation.hasFeature.call(document); })",
            "throwsType(function () { Object.getOwnPropertyDescriptor(Document.prototype, 'implementation').get.call(document.body); })",
            // hasAttributes.
            "(function () {
               var element = document.createElement('div');
               var empty = !element.hasAttributes();
               element.setAttribute('id', 'x');
               var present = element.hasAttributes();
               element.removeAttribute('id');
               return empty && present && !element.hasAttributes();
             })()",
            // insertAdjacentElement's four positions.
            "(function () {
               var anchor = build(['a']);
               var host = wrap(anchor);
               var before = document.createElement('b');
               anchor.insertAdjacentElement('beforebegin', before);
               return host.innerHTML === '<b></b><div><a></a></div>';
             })()",
            "(function () {
               var anchor = build(['a']);
               var after = document.createElement('b');
               anchor.insertAdjacentElement('beforeEnd', after);
               return anchor.innerHTML === '<a></a><b></b>' && after.parentNode === anchor;
             })()",
            "(function () {
               var anchor = build(['a']);
               var first = document.createElement('b');
               anchor.insertAdjacentElement('AFTERBEGIN', first);
               return anchor.innerHTML === '<b></b><a></a>';
             })()",
            "(function () {
               var anchor = build(['a']);
               var host = wrap(anchor);
               var after = document.createElement('b');
               anchor.insertAdjacentElement('afterend', after);
               return host.innerHTML === '<div><a></a></div><b></b>';
             })()",
            "(function () {
               var anchor = build(['a']);
               return anchor.insertAdjacentElement('beforebegin', document.createElement('b')) === null;
             })()",
            // insertAdjacentText inserts one Text node.
            "(function () {
               var anchor = build(['a']);
               anchor.insertAdjacentText('beforeend', 'x');
               var host = wrap(anchor);
               anchor.insertAdjacentText('afterbegin', 'y');
               return anchor.innerHTML === 'y<a></a>x' && host.innerHTML === '<div>y<a></a>x</div>';
             })()",
            // insertAdjacentHTML parses through the host's fragment parser.
            "(function () {
               var anchor = build(['a']);
               anchor.insertAdjacentHTML('beforeend', '<b></b>text');
               return anchor.innerHTML === '<a></a><b></b>text';
             })()",
            "(function () {
               var anchor = build(['a']);
               anchor.insertAdjacentHTML('afterbegin', '<b></b>');
               return anchor.innerHTML === '<b></b><a></a>';
             })()",
            // Invalid positions are SyntaxError on all three methods, and a
            // document parent is a hierarchy failure for elements.
            "errorName(function () { build(['a']).insertAdjacentElement('nope', document.createElement('b')); }) === 'SyntaxError'",
            "errorName(function () { build(['a']).insertAdjacentText('nope', 'x'); }) === 'SyntaxError'",
            "errorName(function () { build(['a']).insertAdjacentHTML('nope', '<b></b>'); }) === 'SyntaxError'",
            "errorName(function () { document.documentElement.insertAdjacentElement('beforebegin', document.createElement('b')); }) === 'HierarchyRequestError'",
            // insertAdjacentElement takes an Element, not any Node.
            "throwsType(function () { build(['a']).insertAdjacentElement('beforeend', new Text('x')); })",
            // DocumentFragment.getElementById is a scoped, tree-order first match.
            "(function () {
               var fragment = document.createDocumentFragment();
               if (typeof fragment.getElementById !== 'function') { return false; }
               if (fragment.getElementById('missing') !== null) { return false; }
               var first = document.createElement('div');
               first.id = 'target';
               var second = document.createElement('span');
               second.setAttribute('id', 'target');
               var nested = document.createElement('i');
               nested.setAttribute('id', 'nested');
               first.appendChild(nested);
               fragment.appendChild(first);
               fragment.appendChild(second);
               return fragment.getElementById('target') === first
                 && fragment.getElementById('nested') === nested
                 && fragment.getElementById('') === null;
             })()",
            // An element-scoped lookup does not see itself.
            "(function () {
               var outer = document.createElement('div');
               outer.setAttribute('id', 'outer');
               var inner = document.createElement('span');
               inner.setAttribute('id', 'inner');
               outer.appendChild(inner);
               return outer.getElementById('inner') === inner && outer.getElementById('outer') === null;
             })()",
            "throwsType(function () { DocumentFragment.prototype.getElementById.call(new Text('x'), 'x'); })",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }
    #[test]
    fn dom_namespace_element_and_attribute_surfaces() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var urn = 'urn:x';
             var el = document.createElementNS(urn, 'p:div');
             function throwsName(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }",
        )?;

        for source in [
            // Method shape: two required arguments, spec names and lengths.
            "typeof document.createElementNS === 'function'",
            "document.createElementNS.length === 2",
            "Element.prototype.setAttributeNS.length === 3",
            "Element.prototype.getAttributeNS.length === 2",
            "Element.prototype.removeAttributeNS.length === 2",
            "Element.prototype.hasAttributeNS.length === 2",
            // Arbitrary namespace data reaches prefix/localName/tagName/nodeName.
            "el.prefix === 'p'",
            "el.localName === 'div'",
            "el.tagName === 'p:div'",
            "el.nodeName === 'p:div'",
            "el.namespaceURI === 'urn:x'",
            "Object.getPrototypeOf(el) === Element.prototype",
            // HTML namespace keeps the fast path and uppercases tagName.
            "document.createElementNS('http://www.w3.org/1999/xhtml', 'span').tagName === 'SPAN'",
            "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').tagName === 'HTML:SPAN'",
            "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').prefix === 'html'",
            "document.createElementNS('http://www.w3.org/1999/xhtml', 'html:span').localName === 'span'",
            // Null and empty namespaces are the null namespace.
            "document.createElementNS(null, 'div').namespaceURI === null",
            "document.createElementNS(undefined, 'div').namespaceURI === null",
            "document.createElementNS('', 'div').namespaceURI === null",
            // Error mapping.
            "throwsName(function () { document.createElementNS('urn:x', '1bad'); }) === 'InvalidCharacterError'",
            "throwsName(function () { document.createElementNS(null, 'p:div'); }) === 'NamespaceError'",
            "throwsName(function () { document.createElementNS('urn:x', 'xml:lang'); }) === 'NamespaceError'",
            "throwsName(function () { document.createElement('div').setAttributeNS(null, 'p:a', 'v'); }) === 'NamespaceError'",
            // Namespaced attribute identity and lookup.
            "el.setAttributeNS('urn:one', 'a:name', '1'); el.setAttributeNS('urn:two', 'b:name', '2'); true",
            "el.getAttributeNS('urn:one', 'name') === '1'",
            "el.getAttributeNS('urn:two', 'name') === '2'",
            "el.getAttributeNS('urn:three', 'name') === null",
            "el.hasAttributeNS('urn:one', 'name') === true",
            "el.hasAttributeNS('urn:three', 'name') === false",
            "el.getAttributeNS('urn:one', 'a:name') === null",
            "el.getAttributeNames().join(',') === 'a:name,b:name'",
            // The snapshot carries the Attr-shaped reflection members.
            "el.attributes.length === 2",
            "el.attributes[0].name === 'a:name'",
            "el.attributes[0].localName === 'name'",
            "el.attributes[0].prefix === 'a'",
            "el.attributes[0].namespaceURI === 'urn:one'",
            "el.attributes[0].value === '1'",
            // setAttribute compares qualified names across namespaces.
            "el.setAttribute('a:name', 'qualified'); el.getAttributeNS('urn:one', 'name') === 'qualified'",
            // Removal is by (namespace, local name).
            "el.removeAttributeNS('urn:one', 'name'); el.hasAttributeNS('urn:one', 'name') === false && el.getAttributeNS('urn:two', 'name') === '2'",
            // Wrong receivers are TypeErrors, not DOMExceptions.
            "throwsName(function () { Document.prototype.createElementNS.call(document.body, 'urn:x', 'p:div'); }) === 'TypeError'",
            "throwsName(function () { Element.prototype.setAttributeNS.call(document, 'urn:x', 'p:a', 'v'); }) === 'TypeError'",
            "throwsName(function () { Element.prototype.getAttributeNS.call(document.createTextNode('x'), 'urn:x', 'a'); }) === 'TypeError'",
            "throwsName(function () { Element.prototype.hasAttributeNS.call({}, 'urn:x', 'a'); }) === 'TypeError'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }
    #[test]
    fn dom_range_interface_shape_and_construction() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        for source in [
            "typeof Range === 'function'",
            "typeof StaticRange === 'function'",
            "Range.length === 0",
            "StaticRange.length === 1",
            "Range.prototype.constructor === Range",
            "Reflect.ownKeys(Range.prototype).includes(Symbol.toStringTag)",
            "Range.START_TO_START === 0 && Range.START_TO_END === 1 && \
             Range.END_TO_END === 2 && Range.END_TO_START === 3",
            "Range.prototype.START_TO_START === 0 && Range.prototype.START_TO_END === 1 && \
             Range.prototype.END_TO_END === 2 && Range.prototype.END_TO_START === 3",
            "typeof document.createRange === 'function'",
            "Object.prototype.toString.call(new Range()) === '[object Range]'",
            "Object.prototype.toString.call(document.createRange()) === '[object Range]'",
            "document.createRange() instanceof Range",
            "document.createRange() instanceof StaticRange === false",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        eval(
            &mut realm,
            "var fresh = new Range();
             function throwsName(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }
             var illegal = false;
             try { Range(); } catch (error) { illegal = error instanceof TypeError; }",
        )?;
        for source in [
            "illegal",
            "fresh.startContainer === document",
            "fresh.startOffset === 0",
            "fresh.endContainer === document",
            "fresh.endOffset === 0",
            "fresh.collapsed === true",
            "fresh.commonAncestorContainer === document",
            "document.createRange() !== document.createRange()",
            "document.createRange() !== document.createRange().cloneRange()",
            "throwsName(function () { Range.prototype.startContainer.call({}); }) === 'TypeError'",
            "throwsName(function () { Range.prototype.setStart.call(new StaticRange({ \
                 startContainer: document, startOffset: 0, endContainer: document, endOffset: 0 \
             }), document, 0); }) === 'TypeError'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn dom_range_boundary_points_setters_and_collapse() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var host = document.createElement('div');
             var text = document.createTextNode('abcdef');
             host.appendChild(text);
             document.body.appendChild(host);
             var range = document.createRange();
             range.setStart(text, 1);
             var afterStart = [range.startContainer === text, range.startOffset,
                               range.endContainer === text, range.endOffset, range.collapsed];
             range.setEnd(text, 4);
             var afterEnd = [range.startOffset, range.endOffset, range.collapsed, range.toString()];
             // Reversing the end before the start collapses both to the new point.
             range.setEnd(text, 0);
             var reversed = [range.startOffset, range.endOffset, range.collapsed];
             range.setStart(host, 0);
             range.setEnd(host, 1);
             var selected = [range.startContainer === host, range.startOffset, range.endOffset,
                             range.collapsed, range.commonAncestorContainer === host, range.toString()];
             range.collapse(true);
             var collapsedStart = [range.startOffset, range.endOffset, range.collapsed];
             range.collapse();
             var collapsedDefault = [range.startOffset, range.endOffset, range.collapsed];",
        )?;

        assert_eval(&mut realm, "afterStart.join(',')", "true,1,true,1,true")?;
        assert_eval(&mut realm, "afterEnd.join(',')", "1,4,false,bcd")?;
        assert_eval(&mut realm, "reversed.join(',')", "0,0,true")?;
        assert_eval(
            &mut realm,
            "selected.join(',')",
            "true,0,1,false,true,abcdef",
        )?;
        assert_eval(&mut realm, "collapsedStart.join(',')", "0,0,true")?;
        // `collapse()` defaults to `toStart = false`, the spec's default.
        assert_eval(&mut realm, "collapsedDefault.join(',')", "0,0,true")?;

        // out-of-range offsets and doctype containers
        eval(
            &mut realm,
            "var doctype = document.implementation.createDocumentType('html', '', '');
             function nameOf(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }
             var beyond = nameOf(function () { range.setStart(text, 7); });
             var negative = nameOf(function () { range.setStart(text, -1); });
             var wrongKind = nameOf(function () { range.setStart(doctype, 0); });
             // Web IDL wraps a negative offset to an unsigned long.
             var wrapped = range.startOffset;",
        )?;
        assert_eval(&mut realm, "beyond", "IndexSizeError")?;
        // `-1` wraps to 4294967295, which is still past the node's length.
        assert_eval(&mut realm, "negative", "IndexSizeError")?;
        assert_eval(&mut realm, "wrongKind", "InvalidNodeTypeError")?;
        assert_eval(&mut realm, "wrapped", "0")?;

        // before/after setters use the parent's child index.
        eval(
            &mut realm,
            "var block = document.createElement('div');
             var first = document.createTextNode('a');
             var middle = document.createTextNode('b');
             var last = document.createTextNode('c');
             block.appendChild(first);
             block.appendChild(middle);
             block.appendChild(last);
             document.body.appendChild(block);
             var sibling = document.createRange();
             sibling.setStartBefore(middle);
             sibling.setEndAfter(middle);
             var beforeAfter = [sibling.startOffset, sibling.endOffset, sibling.toString()];
             sibling.setStartAfter(last);
             var single = [sibling.startOffset, sibling.endOffset, sibling.collapsed];",
        )?;
        assert_eval(&mut realm, "beforeAfter.join(',')", "1,2,b")?;
        assert_eval(&mut realm, "single.join(',')", "3,3,true")?;
        Ok(())
    }

    #[test]
    fn dom_range_select_node_and_compare_modes() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var host = document.createElement('div');
             var text = document.createTextNode('abcdef');
             var span = document.createElement('span');
             span.appendChild(document.createTextNode('hi'));
             host.appendChild(text);
             host.appendChild(span);
             document.body.appendChild(host);

             var range = document.createRange();
             range.selectNode(span);
             var selectedNode = [range.startContainer === host, range.startOffset,
                                 range.endContainer === host, range.endOffset, range.toString()];
             range.selectNodeContents(span);
             var selectedContents = [range.startContainer === span, range.startOffset,
                                     range.endOffset, range.toString()];
             range.selectNodeContents(text);
             var selectedText = [range.startOffset, range.endOffset, range.collapsed];

             var left = document.createRange();
             left.setStart(text, 1);
             left.setEnd(text, 4);
             var right = document.createRange();
             right.setStart(text, 2);
             right.setEnd(text, 5);
             var points = [left.comparePoint(text, 0), left.comparePoint(text, 3),
                           left.comparePoint(text, 6), left.comparePoint(host, 0),
                           left.comparePoint(host, 2)];
             var modes = [
               left.compareBoundaryPoints(Range.START_TO_START, right),
               left.compareBoundaryPoints(Range.START_TO_END, right),
               left.compareBoundaryPoints(Range.END_TO_END, right),
               left.compareBoundaryPoints(Range.END_TO_START, right),
             ];
             var invalid = false;
             try { left.compareBoundaryPoints(9, right); }
             catch (error) { invalid = error.name === 'NotSupportedError'; }
             var wrongType = false;
             try { left.compareBoundaryPoints(Range.START_TO_START, {}); }
             catch (error) { wrongType = error instanceof TypeError; }",
        )?;

        assert_eval(&mut realm, "selectedNode.join(',')", "true,1,true,2,hi")?;
        assert_eval(&mut realm, "selectedContents.join(',')", "true,0,1,hi")?;
        assert_eval(&mut realm, "selectedText.join(',')", "0,6,false")?;
        assert_eval(&mut realm, "points.join(',')", "-1,0,1,-1,1")?;
        assert_eval(&mut realm, "modes.join(',')", "-1,1,-1,-1")?;
        assert_eval(&mut realm, "invalid", "true")?;
        assert_eval(&mut realm, "wrongType", "true")?;

        // Ranges in different trees are WrongDocumentError for comparePoint and
        // compareBoundaryPoints, and `false` for isPointInRange/intersectsNode.
        eval(
            &mut realm,
            "var other = document.createDocumentFragment();
             var stray = document.createTextNode('zz');
             other.appendChild(stray);
             var elsewhere = document.createRange();
             elsewhere.selectNodeContents(stray);
             function nameOf(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }
             var pointError = nameOf(function () { left.comparePoint(stray, 0); });
             var boundaryError = nameOf(function () {
               left.compareBoundaryPoints(Range.START_TO_START, elsewhere);
             });
             var notInside = left.isPointInRange(stray, 0);
             var noIntersection = left.intersectsNode(stray);",
        )?;
        assert_eval(&mut realm, "pointError", "WrongDocumentError")?;
        assert_eval(&mut realm, "boundaryError", "WrongDocumentError")?;
        assert_eval(&mut realm, "notInside", "false")?;
        assert_eval(&mut realm, "noIntersection", "false")?;
        Ok(())
    }

    #[test]
    fn dom_range_clone_extract_delete_and_fragments() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var block = document.createElement('div');
             var first = document.createTextNode('ab');
             var bold = document.createElement('b');
             bold.appendChild(document.createTextNode('cd'));
             var last = document.createTextNode('ef');
             block.appendChild(first);
             block.appendChild(bold);
             block.appendChild(last);
             document.body.appendChild(block);

             var cloneRange = document.createRange();
             cloneRange.setStart(first, 1);
             cloneRange.setEnd(last, 1);
             var clone = cloneRange.cloneContents();
             var cloneShape = [clone.nodeType, clone.textContent, block.textContent,
                               cloneRange.startOffset, cloneRange.endOffset];

             // A fragment is a real host node: appendChild and selectors work.
             var holder = document.createElement('section');
             holder.appendChild(clone);
             var holderShape = [holder.textContent, holder.querySelector('b').textContent,
                                holder.childNodes.length];

             var extractedRange = document.createRange();
             extractedRange.setStart(first, 1);
             extractedRange.setEnd(last, 1);
             var extracted = extractedRange.extractContents();
             var extractedShape = [extracted.textContent, block.textContent, block.childNodes.length,
                                   extractedRange.collapsed, extractedRange.startContainer === block,
                                   extractedRange.startOffset];

             var deletedRange = document.createRange();
             block.appendChild(bold);
             deletedRange.setStartBefore(first);
             deletedRange.setEnd(last, 1);
             deletedRange.deleteContents();
             var deletedShape = [deletedRange.collapsed, deletedRange.toString()];",
        )?;

        assert_eval(&mut realm, "cloneShape.join(',')", "11,bcde,abcdef,1,1")?;
        assert_eval(&mut realm, "holderShape.join(',')", "bcde,cd,3")?;
        assert_eval(
            &mut realm,
            "extractedShape.join(',')",
            "bcde,af,2,true,true,1",
        )?;
        // After `deleteContents` the block keeps only the trimmed last text node.
        assert_eval(&mut realm, "deletedShape.join(',')", "true,")?;
        Ok(())
    }

    #[test]
    fn dom_range_insert_surround_and_stringify() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var paragraph = document.createElement('p');
             var text = document.createTextNode('abcdef');
             paragraph.appendChild(text);
             document.body.appendChild(paragraph);

             var range = document.createRange();
             range.setStart(text, 3);
             range.setEnd(text, 3);
             var em = document.createElement('em');
             em.textContent = 'X';
             range.insertNode(em);
             var inserted = [paragraph.childNodes.length,
                             paragraph.childNodes[0].textContent,
                             paragraph.childNodes[1] === em,
                             paragraph.childNodes[2].textContent,
                             range.collapsed, range.startOffset, range.endOffset,
                             paragraph.textContent];

             var wrapHost = document.createElement('div');
             var wrapText = document.createTextNode('Hello world');
             wrapHost.appendChild(wrapText);
             document.body.appendChild(wrapHost);
             var wrapRange = document.createRange();
             wrapRange.setStart(wrapText, 0);
             wrapRange.setEnd(wrapText, 5);
             var wrapper = document.createElement('b');
             wrapRange.surroundContents(wrapper);
             var surrounded = [wrapHost.textContent, wrapHost.querySelector('b').textContent,
                               wrapRange.startContainer === wrapHost, wrapRange.startOffset,
                               wrapRange.endOffset, wrapRange.toString()];

             var whole = document.createRange();
             whole.selectNodeContents(wrapHost);
             var textified = [whole.toString(), whole.collapsed, whole.commonAncestorContainer === wrapHost];",
        )?;

        assert_eval(
            &mut realm,
            "inserted.join(',')",
            "3,abc,true,def,false,3,2,abcXdef",
        )?;
        assert_eval(
            &mut realm,
            "surrounded.join(',')",
            "Hello world,Hello,true,1,2,Hello",
        )?;
        assert_eval(&mut realm, "textified.join(',')", "Hello world,false,true")?;
        Ok(())
    }

    #[test]
    fn dom_static_range_constructor_validation() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        let _body = dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        eval(
            &mut realm,
            "var text = document.createTextNode('abcdef');
             var stat = new StaticRange({ startContainer: text, startOffset: 1,
                                          endContainer: text, endOffset: 4 });
             var shape = [stat.startContainer === text, stat.startOffset,
                          stat.endContainer === text, stat.endOffset, stat.collapsed,
                          stat instanceof StaticRange, stat instanceof Range];
             // §5.5 keeps the values as written: no normalization, no offset check.
             var inverted = new StaticRange({ startContainer: text, startOffset: 4,
                                              endContainer: text, endOffset: 1 });
             var beyondLength = new StaticRange({ startContainer: text, startOffset: 0,
                                                  endContainer: text, endOffset: 99 });
             var positional = new StaticRange(text, 2, text, 3);
             function nameOf(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }
             var missingArgument = nameOf(function () { new StaticRange(); });
             var missingMember = nameOf(function () {
               new StaticRange({ startContainer: text, startOffset: 0, endContainer: text });
             });
             var nullContainer = nameOf(function () {
               new StaticRange({ startContainer: null, startOffset: 0,
                                 endContainer: text, endOffset: 0 });
             });
             var doctype = document.implementation.createDocumentType('html', '', '');
             var doctypeContainer = nameOf(function () {
               new StaticRange({ startContainer: doctype, startOffset: 0,
                                 endContainer: doctype, endOffset: 0 });
             });
             var illegalCall = nameOf(function () { StaticRange(); });",
        )?;

        assert_eval(
            &mut realm,
            "shape.join(',')",
            "true,1,true,4,false,true,false",
        )?;
        assert_eval(
            &mut realm,
            "[inverted.startOffset, inverted.endOffset, inverted.collapsed].join(',')",
            "4,1,false",
        )?;
        assert_eval(
            &mut realm,
            "[beyondLength.startOffset, beyondLength.endOffset].join(',')",
            "0,99",
        )?;
        assert_eval(
            &mut realm,
            "[positional.startOffset, positional.endOffset].join(',')",
            "2,3",
        )?;
        assert_eval(&mut realm, "missingArgument", "TypeError")?;
        assert_eval(&mut realm, "missingMember", "TypeError")?;
        assert_eval(&mut realm, "nullContainer", "TypeError")?;
        assert_eval(&mut realm, "doctypeContainer", "InvalidNodeTypeError")?;
        assert_eval(&mut realm, "illegalCall", "TypeError")?;
        Ok(())
    }

    #[test]
    fn dom_tree_walker_traversal_and_node_filter() -> Result<(), VmError> {
        // The walker sweep evaluates ~90 scripts in one realm, and linked
        // bytecode is kept append-only, so this test needs more than the shared
        // small cage.
        let mut realm = Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 128 * ae_gc::cage::CAGE_CHUNK_SIZE,
            nursery_semi_space_bytes: 4 * ae_gc::cage::CAGE_CHUNK_SIZE,
            tenure_age: 2,
        })?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;

        // body > (div#a > (span#a1 > "one", span#a2 > "two"), div#b > p)
        eval(
            &mut realm,
            "var body = document.body;
             function add(parent, name, text) {
               var node = document.createElement(name);
               parent.appendChild(node);
               if (text !== undefined) node.appendChild(document.createTextNode(text));
               return node;
             }
             var a = add(body, 'div');
             var a1 = add(a, 'span', 'one');
             var a2 = add(a, 'span', 'two');
             var b = add(body, 'div');
             var b1 = add(b, 'p');
             function throwsName(fn) {
               try { fn(); return 'no throw'; } catch (e) { return e.name; }
             }
             function collect(walker, step) {
               var names = [], node;
               while ((node = walker[step]())) names.push(node.nodeName);
               return names.join(',');
             }
             function forward(root, show, filter) {
               return collect(document.createTreeWalker(root, show, filter), 'nextNode');
             }",
        )?;

        for source in [
            // Interface surface (WHATWG DOM §6.2, §6.3).
            "typeof TreeWalker === 'function'",
            "typeof NodeFilter === 'function'",
            "NodeFilter.FILTER_ACCEPT === 1",
            "NodeFilter.FILTER_REJECT === 2",
            "NodeFilter.FILTER_SKIP === 3",
            "NodeFilter.SHOW_ALL === 0xFFFFFFFF",
            "NodeFilter.SHOW_ELEMENT === 1",
            "NodeFilter.SHOW_TEXT === 4",
            "NodeFilter.SHOW_CDATA_SECTION === 8",
            "NodeFilter.SHOW_COMMENT === 0x80",
            "NodeFilter.SHOW_DOCUMENT === 0x100",
            "NodeFilter.SHOW_DOCUMENT_FRAGMENT === 0x400",
            "!('prototype' in NodeFilter)",
            "NodeFilter.SHOW_TEXT === 4",
            "TreeWalker.prototype.nextNode.length === 0",
            "document.createTreeWalker.length === 1",
            "Object.prototype.toString.call(document.createTreeWalker(body)) === '[object TreeWalker]'",
            // Defaults: current starts at root, SHOW_ALL, no filter.
            "document.createTreeWalker(body).root === body",
            "document.createTreeWalker(body).currentNode === body",
            "document.createTreeWalker(body).whatToShow === 0xFFFFFFFF",
            "document.createTreeWalker(body).filter === null",
            "document.createTreeWalker(body, undefined).whatToShow === 0xFFFFFFFF",
            "document.createTreeWalker(body, 0, null).filter === null",
            "document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, null).whatToShow === 1",
            // `whatToShow` is an unsigned long: modulo 2^32, not clamped.
            "document.createTreeWalker(body, 4294967296).whatToShow === 0",
            "document.createTreeWalker(body, -1).whatToShow === 0xFFFFFFFF",
            // The filter object is returned by identity.
            "var keep = function () { return 1; }; document.createTreeWalker(body, 0, keep).filter === keep",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // Full pre-order traversal, forward and backward.
        assert_eval(
            &mut realm,
            "forward(body, NodeFilter.SHOW_ALL)",
            "DIV,SPAN,#text,SPAN,#text,DIV,P",
        )?;
        assert_eval(
            &mut realm,
            "forward(body, NodeFilter.SHOW_ELEMENT)",
            "DIV,SPAN,SPAN,DIV,P",
        )?;
        assert_eval(
            &mut realm,
            "forward(body, NodeFilter.SHOW_TEXT)",
            "#text,#text",
        )?;
        assert_eval(
            &mut realm,
            "forward(body, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT)",
            "DIV,SPAN,#text,SPAN,#text,DIV,P",
        )?;
        assert_eval(&mut realm, "forward(body, NodeFilter.SHOW_COMMENT)", "")?;
        assert_eval(
            &mut realm,
            "var wf = document.createTreeWalker(body);
             collect(wf, 'nextNode');
             collect(wf, 'previousNode')",
            "DIV,#text,SPAN,#text,SPAN,DIV,BODY",
        )?;

        // FILTER_SKIP descends into the node, FILTER_REJECT prunes the subtree.
        assert_eval(
            &mut realm,
            "var spans = function (node) {
               if (node.nodeName === 'SPAN') return NodeFilter.FILTER_ACCEPT;
               return node.nodeType === 1 ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_REJECT;
             };
             forward(body, NodeFilter.SHOW_ALL, spans)",
            "SPAN,SPAN",
        )?;
        assert_eval(
            &mut realm,
            "var onlyP = function (node) {
               return node.nodeName === 'P' ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_REJECT;
             };
             forward(body, NodeFilter.SHOW_ALL, onlyP)",
            "",
        )?;
        assert_eval(
            &mut realm,
            "forward(body, NodeFilter.SHOW_ELEMENT, {
               acceptNode: function (node) { return node.nodeName === 'P' ? 1 : 3; }
             })",
            "P",
        )?;
        // A filter that skips every node still visits the whole subtree.
        assert_eval(
            &mut realm,
            "document.createTreeWalker(body, 0xFFFFFFFF, function () { return 3; }).nextNode() === null",
            "true",
        )?;
        // The return value is an unsigned short: 1.7 truncates to FILTER_ACCEPT.
        assert_eval(
            &mut realm,
            "document.createTreeWalker(body, 0xFFFFFFFF, function () { return 1.7; }).nextNode() === a",
            "true",
        )?;

        // The whatToShow mask answers before the callback runs.
        assert_eval(
            &mut realm,
            "var calls = 0;
             document.createTreeWalker(body, NodeFilter.SHOW_TEXT, function () { calls++; return 1; }).nextNode();
             calls === 1",
            "true",
        )?;

        // Child and sibling traversal.
        for source in [
            "var we = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we.firstChild() === a",
            "var we2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we2.lastChild() === b",
            "var we3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we3.currentNode = a; we3.nextSibling() === b",
            "var we4 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); we4.currentNode = b; we4.previousSibling() === a",
            "document.createTreeWalker(body, 0xFFFFFFFF, spans).firstChild() === a1",
            "document.createTreeWalker(body, 0xFFFFFFFF, spans).lastChild() === a2",
            "document.createTreeWalker(body, 0xFFFFFFFF, onlyP).firstChild() === null",
            "document.createTreeWalker(body, 0xFFFFFFFF, onlyP).lastChild() === null",
            // A rejected sibling prunes its subtree; a skipped one is descended.
            "var wr = document.createTreeWalker(body, 0xFFFFFFFF, onlyP); wr.currentNode = a; wr.nextSibling() === null",
            "var wskip = document.createTreeWalker(body, 0xFFFFFFFF, spans); wskip.currentNode = a1; wskip.nextSibling() === a2",
            // parentNode walks up through accepted ancestors and can answer the root.
            "var wp = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp.currentNode = a1; wp.parentNode() === a",
            "var wp2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp2.currentNode = a; wp2.parentNode() === body",
            "var wp3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wp3.currentNode = body; wp3.parentNode() === null",
            "var wp4 = document.createTreeWalker(body, 0xFFFFFFFF, spans); wp4.currentNode = a1.firstChild; wp4.parentNode() === a1",
            "var wp5 = document.createTreeWalker(body, 0xFFFFFFFF, spans); wp5.currentNode = a1; wp5.parentNode() === null",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // `currentNode` is a writable Node attribute with no containment check.
        for source in [
            "var wc = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc.currentNode = a2; wc.nextNode() === b",
            "var wc2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc2.currentNode = a; wc2.currentNode === a",
            "var wc3 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc3.currentNode = document; wc3.currentNode === document",
            "var wc4 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc4.currentNode = document; wc4.nextNode() === document.documentElement",
            "var wc5 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT); wc5.currentNode = a; throwsName(function () { wc5.currentNode = 5; }) === 'TypeError' && wc5.currentNode === a",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }

        // The spec `is active` guard throws InvalidStateError on reentrancy.
        assert_eval(
            &mut realm,
            "var reentrant = false;
             var wr2 = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, function (node) {
               if (node.nodeName === 'SPAN') {
                 try { wr2.nextNode(); } catch (e) { reentrant = e.name === 'InvalidStateError'; }
               }
               return NodeFilter.FILTER_ACCEPT;
             });
             wr2.nextNode();
             wr2.nextNode();
             reentrant && wr2.nextNode() === a2",
            "true",
        )?;

        // Brands, constructors, and argument conversion.
        for source in [
            "throwsName(function () { new TreeWalker(); }) === 'TypeError'",
            "throwsName(function () { TreeWalker(); }) === 'TypeError'",
            "throwsName(function () { new NodeFilter(); }) === 'TypeError'",
            "throwsName(function () { TreeWalker.prototype.nextNode.call({}); }) === 'TypeError'",
            "throwsName(function () { TreeWalker.prototype.parentNode.call(document.body); }) === 'TypeError'",
            "throwsName(function () { Document.prototype.createTreeWalker.call(body, body); }) === 'TypeError'",
            "throwsName(function () { document.createTreeWalker(); }) === 'TypeError'",
            "throwsName(function () { document.createTreeWalker({}); }) === 'TypeError'",
            "throwsName(function () { document.createTreeWalker(body, 0, 5); }) === 'TypeError'",
            // A callback interface accepts any object at conversion time; a
            // non-callable `acceptNode` is only reported when a traversal
            // actually filters a node (Web IDL §3.11.3, WHATWG DOM §6).
            "var deferred = document.createTreeWalker(body, NodeFilter.SHOW_ELEMENT, { acceptNode: 1 });
             throwsName(function () { deferred.nextNode(); }) === 'TypeError'",
            "throwsName(function () { document.createTreeWalker(body, 0xFFFFFFFF, function () { return Symbol(); }).nextNode(); }) === 'TypeError'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    #[test]
    fn abort_controller_signal_lifecycle_and_event_shape() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var controller = new AbortController();
            var signal = controller.signal;
            var initial = [signal.aborted, signal.reason === undefined,
              controller.signal === signal, signal.onabort === null].join(',');
            var seen = [];
            signal.addEventListener('abort', function (event) {
              seen.push([
                this === signal,
                event.type,
                event.target === signal,
                event.currentTarget === signal,
                event.eventPhase,
                event.isTrusted,
                signal.aborted,
                signal.reason === reason,
                event instanceof Event,
                event instanceof CustomEvent,
              ].join(','));
            });
            var reason = { code: 'stop' };
            // A script-dispatched `abort` event runs listeners but does not set
            // the aborted flag: only the abort steps do.
            var manual = 0;
            signal.addEventListener('abort', function () { manual++; });
            signal.dispatchEvent(new Event('abort'));
            var manualState = [manual, signal.aborted].join(',');
            controller.abort(reason);
            var after = [signal.aborted, signal.reason === reason, seen.length].join(',');
            // A second abort keeps the first reason and does not dispatch again.
            controller.abort({ code: 'ignored' });
            var repeated = [signal.reason === reason, seen.length].join(',');
            var manualAfter = [manual, signal.aborted].join(',');
            ",
        )?;
        assert_eval(&mut realm, "initial", "false,true,true,true")?;
        assert_eval(&mut realm, "manualState", "1,false")?;
        // One record from the script dispatch, one from the real abort.
        assert_eval(&mut realm, "after", "true,true,2")?;
        assert_eval(
            &mut realm,
            "seen[0]",
            "true,abort,true,true,2,false,false,false,true,false",
        )?;
        assert_eval(
            &mut realm,
            "seen[1]",
            "true,abort,true,true,2,true,true,true,true,false",
        )?;
        assert_eval(&mut realm, "manualAfter", "2,true")?;
        assert_eval(&mut realm, "repeated", "true,2")?;
        Ok(())
    }

    #[test]
    fn abort_default_reason_and_throw_if_aborted() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var controller = new AbortController();
            var signal = controller.signal;
            var before = 'passed';
            try { signal.throwIfAborted(); } catch (error) { before = 'threw'; }
            controller.abort();
            var reason = signal.reason;
            var name = reason.name;
            var message = reason.message;
            var thrown = false;
            try { signal.throwIfAborted(); } catch (error) { thrown = error === reason; }
            var explicit = AbortSignal.abort('explicit');
            var defaulted = AbortSignal.abort();
            [before, name, message, thrown, explicit.aborted, explicit.reason,
              defaulted.reason.name].join('|')
            ",
        )?;
        assert_eval(
            &mut realm,
            "[before, name, message, thrown, explicit.aborted, explicit.reason, defaulted.reason.name].join('|')",
            "passed|AbortError|signal is aborted without reason|true|true|explicit|AbortError",
        )?;
        Ok(())
    }

    #[test]
    fn abort_onabort_once_removal_and_dispatch_event() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var controller = new AbortController();
            var signal = controller.signal;
            var log = [];
            var handler = function () { log.push('handler'); };
            var removed = function () { log.push('removed'); };
            signal.onabort = handler;
            var getterMatches = signal.onabort === handler;
            signal.addEventListener('abort', removed);
            signal.removeEventListener('abort', removed);
            signal.addEventListener('abort', function () { log.push('kept'); });
            signal.addEventListener('abort', function () { log.push('once'); }, { once: true });
            var duplicateCount = 0;
            var duplicate = function () { duplicateCount++; };
            signal.addEventListener('abort', duplicate);
            signal.addEventListener('abort', duplicate);
            controller.abort();
            controller.abort();

            var cleared = new AbortController();
            var clearedLog = [];
            cleared.signal.onabort = function () { clearedLog.push('first'); };
            cleared.signal.onabort = null;
            cleared.abort();

            // Assigning a non-callable clears the attribute instead of throwing.
            var nonCallable = new AbortController();
            var nonCallableLog = [];
            nonCallable.signal.onabort = function () { nonCallableLog.push('kept'); };
            nonCallable.signal.onabort = 5;
            var clearedValue = nonCallable.signal.onabort === null;
            nonCallable.abort();

            // A handler object runs through `handleEvent`.
            var handlerObject = new AbortController();
            var objectLog = [];
            handlerObject.signal.onabort = {
              handleEvent: function (event) { objectLog.push(event.type); },
            };
            handlerObject.abort();

            // `stopPropagation` does not suppress the remaining at-target
            // listeners; `stopImmediatePropagation` does.
            var stopLog = [];
            signal.addEventListener('stop', function (event) {
              stopLog.push('first');
              event.stopPropagation();
            });
            signal.addEventListener('stop', function () { stopLog.push('second'); });
            signal.dispatchEvent(new Event('stop'));
            var stopPropagationResult = stopLog.join(',');

            var immediateLog = [];
            signal.addEventListener('immediate', function (event) {
              immediateLog.push('first');
              event.stopImmediatePropagation();
            });
            signal.addEventListener('immediate', function () { immediateLog.push('second'); });
            signal.dispatchEvent(new Event('immediate'));
            var immediateResult = immediateLog.join(',');

            var custom = new Event('custom');
            var customSeen = 0;
            signal.addEventListener('custom', function () { customSeen++; });
            var dispatched = signal.dispatchEvent(custom);

            var reentrant = 'none';
            var looping = new Event('loop');
            signal.addEventListener('loop', function () {
              try { signal.dispatchEvent(looping); } catch (error) { reentrant = error.name; }
            });
            signal.dispatchEvent(looping);
            ",
        )?;
        assert_eval(&mut realm, "getterMatches", "true")?;
        assert_eval(&mut realm, "log.join(',')", "handler,kept,once")?;
        assert_eval(&mut realm, "duplicateCount", "1")?;
        assert_eval(&mut realm, "clearedLog.length", "0")?;
        assert_eval(&mut realm, "clearedValue", "true")?;
        assert_eval(&mut realm, "nonCallableLog.length", "0")?;
        assert_eval(&mut realm, "objectLog.join(',')", "abort")?;
        assert_eval(&mut realm, "stopPropagationResult", "first,second")?;
        assert_eval(&mut realm, "immediateResult", "first")?;
        assert_eval(&mut realm, "customSeen", "1")?;
        assert_eval(&mut realm, "dispatched", "true")?;
        assert_eval(&mut realm, "custom.target === signal", "true")?;
        assert_eval(&mut realm, "custom.currentTarget === null", "true")?;
        assert_eval(&mut realm, "reentrant", "InvalidStateError")?;
        Ok(())
    }

    #[test]
    fn abort_dependents_timeout_option_signal_and_dom_exception() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            // Dependent signals fire after the source in creation order, even
            // when one of them is a flattened intermediate `any`.
            var source = new AbortController();
            var dependents = [
              AbortSignal.any([source.signal]),
              AbortSignal.any([source.signal]),
              AbortSignal.any([source.signal]),
            ];
            dependents.push(AbortSignal.any([dependents[0]]));
            var order = '';
            [source.signal].concat(dependents).forEach(function (signal, index) {
              signal.addEventListener('abort', function () { order += index; });
            });
            var observed = '';
            source.signal.addEventListener('abort', function () {
              observed = [source.signal.aborted, dependents[0].aborted,
                dependents[1].aborted, dependents[2].aborted,
                dependents[3].aborted].join(',');
            });
            source.abort('reason one');
            var dependentsShareReason = dependents.every(function (signal) {
              return signal.reason === 'reason one';
            });

            // `AbortSignal.timeout` schedules on the realm clock and defaults
            // its reason to a fresh TimeoutError DOMException.
            var timed = AbortSignal.timeout(5);
            var timeoutBefore = timed.aborted;
            var timeoutName = '';
            var timeoutSame = false;
            timed.onabort = function () {
              timeoutName = timed.reason.name;
              timeoutSame = timed.reason instanceof DOMException;
            };

            // The `signal` listener option removes a listener when the option
            // signal aborts; an aborted option never installs it.
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            var option = new AbortController();
            var watched = new AbortController();
            var watchedCalls = 0;
            watched.signal.addEventListener('abort', function () { watchedCalls++; },
              { signal: option.signal });
            option.abort();
            watched.abort();
            var alreadyAborted = new AbortController();
            var lateCalls = 0;
            alreadyAborted.signal.addEventListener('abort', function () { lateCalls++; },
              { signal: AbortSignal.abort() });
            alreadyAborted.abort();
            var kept = new AbortController();
            var keptSource = new AbortController();
            var keptCalls = 0;
            kept.signal.addEventListener('abort', function () { keptCalls++; },
              { signal: keptSource.signal });
            kept.abort();
            // The abort algorithm runs before the event, so a listener that
            // watches its own signal is removed before it could fire.
            var selfWatch = new AbortController();
            var selfCalls = 0;
            selfWatch.signal.addEventListener('abort', function () { selfCalls++; },
              { signal: selfWatch.signal });
            selfWatch.abort();
            var optionTypeError = throwsType(function () {
              new AbortController().signal.addEventListener('abort', function () {}, { signal: 5 });
            });

            // The DOMException interface object, its prototype chain, slots,
            // legacy code, and legacy constants.
            var exception = new DOMException('boom', 'AbortError');
            var defaults = new DOMException();
            var exceptionShape = [
              exception instanceof DOMException,
              exception instanceof Error,
              Object.getPrototypeOf(DOMException.prototype) === Error.prototype,
              Object.prototype.toString.call(exception) === '[object DOMException]',
              exception.constructor === DOMException,
              exception.name,
              exception.message,
              exception.code,
              defaults.name,
              defaults.message,
              defaults.code,
              String(exception),
              DOMException.ABORT_ERR,
              DOMException.prototype.ABORT_ERR,
              DOMException.DATA_CLONE_ERR,
            ].join('|');
            var exceptionBrand = throwsType(function () {
              Object.getOwnPropertyDescriptor(DOMException.prototype, 'name').get.call({});
            });
            ",
        )?;
        assert_eval(&mut realm, "order", "01234")?;
        assert_eval(&mut realm, "observed", "true,true,true,true,true")?;
        assert_eval(&mut realm, "dependentsShareReason", "true")?;
        assert_eval(&mut realm, "timeoutBefore", "false")?;
        assert_eq!(realm.next_timer_deadline()?, Some(5));
        assert_eq!(realm.run_due_timers(5)?.fired, 1);
        assert_eval(&mut realm, "timed.aborted", "true")?;
        assert_eval(&mut realm, "timeoutName", "TimeoutError")?;
        assert_eval(&mut realm, "timeoutSame", "true")?;
        assert_eval(&mut realm, "watchedCalls", "0")?;
        assert_eval(&mut realm, "lateCalls", "0")?;
        assert_eval(&mut realm, "keptCalls", "1")?;
        assert_eval(&mut realm, "selfCalls", "0")?;
        assert_eval(&mut realm, "optionTypeError", "true")?;
        assert_eval(
            &mut realm,
            "exceptionShape",
            "true|true|true|true|true|AbortError|boom|20|Error||0|AbortError: boom|20|20|25",
        )?;
        assert_eval(&mut realm, "exceptionBrand", "true")?;
        assert_eval(
            &mut realm,
            "Object.getOwnPropertyDescriptor(DOMException.prototype, 'code').get.name",
            "get code",
        )?;
        Ok(())
    }

    #[test]
    fn abort_signal_any_composes_sources() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            var first = new AbortController();
            var second = new AbortController();
            var any = AbortSignal.any([first.signal, second.signal]);
            var log = [];
            any.addEventListener('abort', function (event) {
              log.push(event.target === any);
              log.push(any.reason);
            });
            first.abort('primary');
            var composed = [any.aborted, any.reason === 'primary', log.join(':')].join('|');
            // The composed signal is already aborted, so a later source is inert.
            second.abort('late');
            var stable = [any.reason === 'primary', log.length === 2].join(',');

            var empty = AbortSignal.any([]);
            var pre = AbortSignal.abort('pre');
            var derived = AbortSignal.any([pre]);
            var shortCircuit = [derived.aborted, derived.reason].join(',');
            var rejected = false;
            try { AbortSignal.any([{}]); } catch (error) { rejected = error instanceof TypeError; }
            [composed, stable, empty.aborted, shortCircuit, rejected].join('#')
            ",
        )?;
        assert_eval(
            &mut realm,
            "[composed, stable, empty.aborted, shortCircuit, rejected].join('#')",
            "true|true|true:primary#true,true#false#true,pre#true",
        )?;
        Ok(())
    }

    #[test]
    fn abort_signal_shape_brand_and_interface_objects() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            r"
            function throwsType(fn) {
              try { fn(); return false; } catch (error) { return error instanceof TypeError; }
            }
            var signal = new AbortController().signal;
            var shapes = [
              Object.getPrototypeOf(signal) === AbortSignal.prototype,
              signal.constructor === AbortSignal,
              Object.prototype.toString.call(signal) === '[object AbortSignal]',
              Object.prototype.toString.call(new AbortController()) === '[object AbortController]',
              typeof AbortSignal.abort === 'function',
              typeof AbortSignal.any === 'function',
              typeof AbortSignal.timeout === 'function',
              AbortController.length === 0,
              AbortSignal.abort.length === 0,
              AbortSignal.any.length === 1,
              AbortSignal.timeout.length === 1,
              signal.addEventListener.length === 2,
              signal.removeEventListener.length === 2,
              signal.dispatchEvent.length === 1,
              signal.throwIfAborted.length === 0,
              signal.aborted === false && signal.reason === undefined,
            ].join(',');
            var illegal = throwsType(function () { AbortSignal(); })
              && throwsType(function () { new AbortSignal(); })
              && throwsType(function () { AbortController(); });
            var reasonGetter = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'reason').get;
            var signalGetter = Object.getOwnPropertyDescriptor(AbortController.prototype, 'signal').get;
            var branded = throwsType(function () { reasonGetter.call({}); })
              && throwsType(function () { signalGetter.call({}); })
              && throwsType(function () { AbortController.prototype.abort.call(Object.create(AbortController.prototype)); });
            shapes + '|' + illegal + '|' + branded
            ",
        )?;
        assert_eval(
            &mut realm,
            "shapes + '|' + illegal + '|' + branded",
            "true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true|true|true",
        )?;
        Ok(())
    }

    #[test]
    fn abort_listeners_and_reasons_survive_major_collection() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var controller = new AbortController();
             var calls = 0;
             var reasonObject = { tag: 'gc' };
             controller.signal.addEventListener('abort', function () { calls++; });
             controller.signal.onabort = function () { calls += 10; };",
        )?;
        realm.collect_major()?;
        eval(&mut realm, "controller.abort(reasonObject);")?;
        assert_eval(&mut realm, "calls", "11")?;
        assert_eval(
            &mut realm,
            "controller.signal.reason === reasonObject",
            "true",
        )?;
        assert_eval(
            &mut realm,
            "Object.getPrototypeOf(controller.signal) === AbortSignal.prototype",
            "true",
        )?;
        Ok(())
    }

    /// Spec: Resize Observer 1 §3.4 — once initial observations have been
    /// delivered, subsequent rendering updates with an unchanged
    /// `DomHost::layout_revision()` skip observer sampling completely until
    /// layout revision advances or a new target is observed.
    #[test]
    fn layout_observers_skip_idle_ticks_when_layout_revision_is_unchanged() -> Result<(), VmError> {
        use std::sync::{
            Arc,
            atomic::{AtomicU64, AtomicUsize, Ordering},
        };

        let rev = Arc::new(AtomicU64::new(1));
        let calls = Arc::new(AtomicUsize::new(0));
        let mut dom = TestDom::new();
        dom.layout_rev = Some(Arc::clone(&rev));
        dom.metrics_calls = Some(Arc::clone(&calls));
        let mut realm = Realm::with_config(crate::test_config())?;
        realm.install_dom(Box::new(dom))?;
        realm.eval(
            "var html = document.createElement('html');
             var body = document.createElement('body');
             var el = document.createElement('div');
             html.appendChild(body);
             body.appendChild(el);
             document.appendChild(html);
             window.__hits = 0;
             var ro = new ResizeObserver(function () { window.__hits++; });
             ro.observe(el);",
        )?;
        let after_initial = calls.load(Ordering::Relaxed);
        assert!(after_initial >= 1, "initial observe must sample layout");
        for step in 1..=10 {
            realm.run_rendering_update(f64::from(step) * 16.0)?;
        }
        assert_eq!(
            calls.load(Ordering::Relaxed),
            after_initial,
            "idle ticks with unchanged layout_revision must not re-sample observers"
        );
        rev.store(2, Ordering::Relaxed);
        realm.run_rendering_update(200.0)?;
        assert!(
            calls.load(Ordering::Relaxed) > after_initial,
            "advancing layout_revision must re-sample observers"
        );
        Ok(())
    }
}

#[cfg(test)]
mod webidl_contract_tests {
    use super::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    fn assert_eval(realm: &mut Realm, source: &str, expected: &str) -> Result<(), VmError> {
        assert_eq!(eval(realm, source)?, expected, "{source}");
        Ok(())
    }

    /// Spec: WHATWG Web IDL §3.7.1–§3.7.5 — interface members are enumerable,
    /// constants are enumerable and non-configurable on both the interface
    /// object and its prototype, callback interfaces have no `prototype`
    /// property, and DOM mixins live on their including interfaces.
    #[test]
    fn webidl_descriptor_enumerability_constants_and_mixins() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = super::dom_tests::TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        for source in [
            "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').enumerable === true",
            "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').writable === false",
            "Object.getOwnPropertyDescriptor(Range, 'START_TO_START').configurable === false",
            "Object.getOwnPropertyDescriptor(Range.prototype, 'START_TO_END').enumerable === true",
            "Object.getOwnPropertyDescriptor(Blob.prototype, 'size').enumerable === true",
            "Object.getOwnPropertyDescriptor(URL.prototype, 'href').enumerable === true",
            "Object.getOwnPropertyDescriptor(URL, 'parse').enumerable === true",
            "Object.getOwnPropertyDescriptor(URLSearchParams.prototype, 'append').enumerable === true",
            "webkitURL === URL",
            "!('prototype' in NodeFilter)",
            "Object.getOwnPropertyDescriptor(NodeFilter, 'FILTER_ACCEPT').enumerable === true",
            "NodeFilter.FILTER_ACCEPT === 1 && NodeFilter.SHOW_ALL === 4294967295",
            "Object.prototype.toString.call(document) === '[object Document]'",
            "Object.prototype.toString.call(document.documentElement) === '[object HTMLHtmlElement]'",
            "Object.prototype.toString.call(document.createElement('div')) === '[object HTMLDivElement]'",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'append')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'prepend')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'replaceChildren')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'remove')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'previousElementSibling')",
            "Object.prototype.hasOwnProperty.call(Document.prototype, 'append')",
            "Object.prototype.hasOwnProperty.call(DocumentFragment.prototype, 'append')",
            "Object.prototype.hasOwnProperty.call(CharacterData.prototype, 'remove')",
            "Object.prototype.hasOwnProperty.call(DocumentType.prototype, 'before')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'namespaceURI')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'prefix')",
            "Object.prototype.hasOwnProperty.call(Element.prototype, 'localName')",
            "!Object.prototype.hasOwnProperty.call(Node.prototype, 'append')",
            "!Object.prototype.hasOwnProperty.call(Node.prototype, 'children')",
            "!Object.prototype.hasOwnProperty.call(Node.prototype, 'namespaceURI')",
            "Element.prototype[Symbol.unscopables].slot === true",
            "Element.prototype[Symbol.unscopables].append === true",
            "Document.prototype[Symbol.unscopables].append === true",
            "DocumentType.prototype[Symbol.unscopables].remove === true",
            "Object.getPrototypeOf(Element.prototype[Symbol.unscopables]) === null",
            "Object.getPrototypeOf(Attr) === Node",
            "Object.getPrototypeOf(Attr.prototype) === Node.prototype",
            "typeof Node.prototype.lookupPrefix === 'function' && Node.prototype.lookupPrefix.length === 1",
            "typeof Element.prototype.webkitMatchesSelector === 'function'",
            "Object.getPrototypeOf(Range.prototype) === NodeRange.prototype",
            "Object.getPrototypeOf(NodeRange.prototype) === AbstractRange.prototype",
            "Object.getPrototypeOf(StaticRange.prototype) === NodeRange.prototype",
            "Object.getPrototypeOf(Range) === NodeRange && Object.getPrototypeOf(NodeRange) === AbstractRange",
            "Object.prototype.hasOwnProperty.call(AbstractRange.prototype, 'startOffset')",
            "!Object.prototype.hasOwnProperty.call(Range.prototype, 'startOffset')",
            "document.createRange() instanceof AbstractRange",
            "document.createRange() instanceof NodeRange",
            "AbstractRange.length === 0 && NodeRange.length === 0 && Range.length === 0 && StaticRange.length === 1",
            "Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type').enumerable === true",
            "'get' in Object.getOwnPropertyDescriptor(MutationRecord.prototype, 'type')",
            "(function () { try { MutationRecord.prototype.type; return false; } catch (e) { return e instanceof TypeError; } })()",
            "Object.getOwnPropertyDescriptor(new Event('foo'), 'isTrusted').configurable === false",
            "Object.getOwnPropertyDescriptor(new Event('foo'), 'isTrusted').enumerable === true",
            "Object.getOwnPropertyDescriptor(NodeList.prototype, 'entries').value === Array.prototype.entries",
            "Object.getOwnPropertyDescriptor(NodeList.prototype, Symbol.iterator).value === Array.prototype[Symbol.iterator]",
            "Object.prototype.hasOwnProperty.call(DOMRect, 'length') && DOMRect.length === 0",
            "Object.prototype.hasOwnProperty.call(DOMMatrixReadOnly, 'length') && DOMMatrixReadOnly.length === 0",
            "Object.prototype.hasOwnProperty.call(DOMMatrix, 'length') && DOMMatrix.length === 0",
            "SVGRect === DOMRect && SVGMatrix === DOMMatrix",
            "URL.canParse.length === 1 && URL.parse.length === 1",
            "new UIEvent('x', { which: 7 }).which === 7",
            "UIEvent.prototype.initUIEvent.length === 1",
            "KeyboardEvent.prototype.initKeyboardEvent.length === 1",
            "CompositionEvent.prototype.initCompositionEvent.length === 1",
            "KeyboardEvent.DOM_KEY_LOCATION_STANDARD === 0 && KeyboardEvent.DOM_KEY_LOCATION_NUMPAD === 3",
            "KeyboardEvent.prototype.DOM_KEY_LOCATION_RIGHT === 2",
            "Object.prototype.hasOwnProperty.call(UIEvent.prototype, 'which')",
            "TextEvent.length === 0",
            "typeof TextEvent.prototype.initTextEvent === 'function'",
            "'get' in Object.getOwnPropertyDescriptor(TextEvent.prototype, 'data')",
            "BeforeUnloadEvent.length === 0",
            "'get' in Object.getOwnPropertyDescriptor(BeforeUnloadEvent.prototype, 'returnValue')",
            "(function () { var e = document.createEvent('TextEvent'); e.initTextEvent('foo'); return e.data === 'undefined'; })()",
            "(function () { var e = document.createEvent('TextEvent'); e.initTextEvent('foo', false, false, null, 'abc'); return e.data === 'abc'; })()",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// Spec: WHATWG HTML §2.6.5 (reflecting content attributes) and §4.8.8
    /// (`HTMLMediaElement` constants) — reflected accessors are real property
    /// accessors with Web IDL getter names, brand checks, and state.
    #[test]
    fn reflected_html_attributes_are_real_named_and_branded() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = super::dom_tests::TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "var input = document.createElement('input');
             input.accept = 'image/*';
             input.required = true;
             input.defaultValue = 'abc';
             input.defaultChecked = true;
             input.maxLength = 5;
             var anchor = document.createElement('a');
             anchor.text = 'label';
             var media = document.createElement('video');
             media.muted = true;
             media.currentTime = 4;
             media.currentTime = -1;
             media.volume = 2;
             var script = document.createElement('script');
             script.src = 'x.js';
             script.defer = true;
             function throwsType(fn) {
               try { fn(); return false; } catch (e) { return e instanceof TypeError; }
             }
             var protoThrows = throwsType(function () { HTMLInputElement.prototype.accept; });
             var setterThrows = throwsType(function () { Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML').set.call({}, 'x'); });",
        )?;
        for source in [
            "input.accept === 'image/*' && input.getAttribute('accept') === 'image/*'",
            "input.required === true && input.hasAttribute('required')",
            "input.hasAttribute('value') && input.getAttribute('value') === 'abc'",
            "input.defaultValue === 'abc'",
            "input.hasAttribute('checked') && input.defaultChecked === true",
            "input.maxLength === 5 && input.getAttribute('maxlength') === '5'",
            "Object.prototype.hasOwnProperty.call(HTMLInputElement.prototype, 'accept')",
            "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'accept').get.name === 'get accept'",
            "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'accept').set.name === 'set accept'",
            "Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'maxLength').enumerable === true",
            "anchor.textContent === 'label' && anchor.text === 'label'",
            "Object.prototype.hasOwnProperty.call(HTMLAnchorElement.prototype, 'text')",
            "Object.getOwnPropertyDescriptor(HTMLAnchorElement.prototype, 'text').get.name === 'get text'",
            "media.muted === true",
            "media.currentTime === 4",
            "media.volume === 1",
            "media.paused === true",
            "Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'paused').set === undefined",
            "Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'currentTime').get.name === 'get currentTime'",
            "HTMLMediaElement.NETWORK_EMPTY === 0 && HTMLMediaElement.HAVE_ENOUGH_DATA === 4",
            "HTMLMediaElement.prototype.NETWORK_LOADING === 2",
            "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').enumerable === true",
            "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').writable === false",
            "Object.getOwnPropertyDescriptor(HTMLMediaElement, 'NETWORK_IDLE').configurable === false",
            "script.getAttribute('src') === 'x.js' && script.src === 'x.js'",
            "script.defer === true && script.hasAttribute('defer')",
            "Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, 'src').get.name === 'get src'",
            "protoThrows && setterThrows",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }

    /// Spec: WHATWG Web IDL §3.7.4 — calling an operation with fewer arguments
    /// than its required count throws `TypeError` before conversions; DOM
    /// methods and URL static operations enforce this at the binding boundary.
    #[test]
    fn webidl_required_arguments_throw_type_error() -> Result<(), VmError> {
        let mut realm = realm()?;
        let mut dom = super::dom_tests::TestDom::new();
        dom.add_skeleton();
        realm.install_dom(Box::new(dom))?;
        eval(
            &mut realm,
            "throwsType = function (fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }",
        )?;
        for source in [
            "throwsType(function () { document.createElement(); })",
            "throwsType(function () { document.querySelector(); })",
            "throwsType(function () { document.documentElement.hasAttributeNS(); })",
            "throwsType(function () { document.documentElement.isEqualNode(); })",
            "throwsType(function () { document.documentElement.insertAdjacentText('beforebegin'); })",
            "throwsType(function () { document.createRange().setStart(document); })",
            "throwsType(function () { document.createRange().compareBoundaryPoints(0); })",
            "throwsType(function () { new KeyboardEvent('x').getModifierState(); })",
            "throwsType(function () { URL.parse(); })",
            "throwsType(function () { URL.canParse(); })",
            "throwsType(function () { new URLSearchParams('a=b').append(); })",
            "throwsType(function () { new URLSearchParams('a=b').delete(); })",
            "throwsType(function () { new URLSearchParams('a=b').get(); })",
            "throwsType(function () { new URLSearchParams('a=b').getAll(); })",
            "throwsType(function () { new URLSearchParams('a=b').has(); })",
            "throwsType(function () { new URLSearchParams('a=b').set(); })",
            "throwsType(function () { EventTarget.prototype.addEventListener.call(null, 'x', null); })",
            "throwsType(function () { EventTarget.prototype.removeEventListener.call(null, 'x', null); })",
            "throwsType(function () { document.moveBefore(document.createElement('p')); })",
            "typeof document.moveBefore === 'function' && document.moveBefore.length === 2",
            "typeof document.customElementRegistry === 'object'",
        ] {
            assert_eval(&mut realm, source, "true")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod gc_native_root_tests {
    use super::{Realm, VmError};

    /// A production-shaped nursery, so an allocating callback scavenges the
    /// young generation while a native builtin still holds values from before
    /// the call. The narrow shared test cage tenures too early to collect
    /// inside one callback.
    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(ae_gc::GcConfig {
            reserved_bytes: 256 * 1024 * 1024,
            nursery_semi_space_bytes: 8 * 1024 * 1024,
            tenure_age: 2,
        })
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    /// Dead-on-the-next-iteration allocation inside a callback: enough cells
    /// to cross the minor trigger, so the scavenge copies live objects to the
    /// survivor space while the builtin still holds the old addresses.
    const ALLOCATE: &str = "for (var i = 0; i < 24000; i += 1) { ({ i: i }); }";

    /// `%TypedArray%.prototype.map` creates the result view, then calls the
    /// callback once per element and writes through the destination handle.
    /// The destination, the receiver, the callback and `thisArg` are native
    /// locals in the builtin — a collecting callback moves the nursery under
    /// them, so they must be native roots reread through their pins.
    #[test]
    fn typed_array_map_keeps_its_result_across_a_collecting_callback() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var sample = new Uint8Array(3);
                 var out = sample.map(function (value, index) {{
                   {ALLOCATE}
                   return index + 1;
                 }});
                 out.length + ':' + out[0] + ':' + out[1] + ':' + out[2]"
            ),
        )?;
        assert_eq!(value, "3:1:2:3");
        Ok(())
    }

    /// `%TypedArray%.prototype.filter` rereads the receiver for every element
    /// read after a callback, and allocates its result only after the last
    /// callback. Both the receiver handle and the retained element list are
    /// native locals across the callback.
    #[test]
    fn typed_array_filter_keeps_its_receiver_across_a_collecting_callback() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var sample = new Uint8Array([1, 2, 3, 4]);
                 var out = sample.filter(function (value) {{
                   {ALLOCATE}
                   return value % 2 === 0;
                 }});
                 out.length + ':' + out[0] + ':' + out[1]"
            ),
        )?;
        assert_eq!(value, "2:2:4");
        Ok(())
    }

    /// The reduce accumulator starts as the `initial` argument and is passed
    /// back into every callback, so it is a mutable native local rather than a
    /// plain value.
    #[test]
    fn typed_array_reduce_keeps_its_accumulator_across_a_collecting_callback() -> Result<(), VmError>
    {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var sample = new Uint8Array([1, 2, 3]);
                 var seed = {{ total: 0 }};
                 var out = sample.reduce(function (accumulator, value) {{
                   {ALLOCATE}
                   accumulator.total += value;
                   return accumulator;
                 }}, seed);
                 (out === seed) + ':' + out.total"
            ),
        )?;
        assert_eq!(value, "true:6");
        Ok(())
    }

    /// `ArrayBuffer.prototype.sliceToImmutable` converts `start` and then
    /// `end`; the second argument is the dispatcher's copy and the `start`
    /// conversion runs page script, so `end` is a native root.
    #[test]
    fn slice_to_immutable_keeps_its_end_bound_across_a_collecting_start() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var buffer = new ArrayBuffer(8);
                 var start = {{ valueOf: function () {{
                   {ALLOCATE}
                   return 2;
                 }} }};
                 var end = {{ valueOf: function () {{ return 6; }} }};
                 var slice = buffer.sliceToImmutable(start, end);
                 slice.byteLength + ':' + slice.immutable"
            ),
        )?;
        assert_eq!(value, "4:true");
        Ok(())
    }

    /// `ApplyStringOrNumericBinaryOperator` converts the left operand and then
    /// the right one. A `valueOf` on the right operand scavenges the nursery
    /// while the freshly created left string is still held by the operator.
    #[test]
    fn add_keeps_its_left_primitive_across_a_collecting_right_operand() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var n = 1;
                 var left = 'a' + n;
                 var right = {{ valueOf: function () {{
                   {ALLOCATE}
                   return 'b';
                 }} }};
                 left + right"
            ),
        )?;
        assert_eq!(value, "a1b");
        Ok(())
    }

    /// `Temporal.Duration.compare` converts `one`, then `two`, then the
    /// options bag. Each conversion runs getters, so the dispatcher's later
    /// arguments are stale copies unless they are native roots.
    #[test]
    fn duration_compare_keeps_its_arguments_across_a_collecting_field() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "var one = {{ days: {{ valueOf: function () {{
                   {ALLOCATE}
                   return 1;
                 }} }} }};
                 var two = {{ days: 2 }};
                 var options = {{ relativeTo: {{ year: 2000, month: 1, day: 1 }} }};
                 String(Temporal.Duration.compare(one, two, options))"
            ),
        )?;
        assert_eq!(value, "-1");
        Ok(())
    }

    /// `FinishDynamicImport` holds the import promise across module evaluation,
    /// which runs the imported module's body (including top-level await) and
    /// can scavenge the nursery. The job's promise is a native root.
    #[test]
    fn dynamic_import_keeps_its_promise_across_collecting_module_evaluation() -> Result<(), VmError>
    {
        let mut realm = realm()?;
        realm.set_script_referrer("/a.js");
        realm.set_module_loader(|id| match id {
            "/big.js" => Ok(format!(
                "{ALLOCATE}
                 export const total = 42;"
            )),
            other => Err(format!("missing module {other}")),
        });
        let value = realm.eval_modules(
            &[(
                "/a.js".to_owned(),
                "const ns = await import('./big.js'); ns.total".to_owned(),
            )],
            "/a.js",
        )?;
        assert_eq!(value.value, "42");
        Ok(())
    }

    /// `with (proxy)` triggers arbitrary JS inside `has`, `get`, and `set` traps
    /// during identifier resolution (`lookup`, `read_found`, `set_name`,
    /// `resolve_name_ref`, `get_name_ref`, `set_name_ref`, `call_name`,
    /// `typeof_name`, `delete_name`). When those traps scavenge/compact the
    /// nursery, the enclosing lexical environment chain, proxy target, receiver,
    /// and assigned value must all remain rooted (ECMA-262 §8.1.1.2).
    #[test]
    fn with_proxy_identifier_ops_keep_roots_across_collecting_traps() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "function run() {{
                   let outer = 'outer-ok';
                   let target = {{ count: 10, tag: 'init', bump(v) {{ return this === proxy ? v + 1 : -1; }} }};
                   let proxy = new Proxy(target, {{
                     has(t, k) {{
                       {ALLOCATE}
                       return k in t;
                     }},
                     get(t, k, r) {{
                       {ALLOCATE}
                       return Reflect.get(t, k, r);
                     }},
                     set(t, k, v, r) {{
                       {ALLOCATE}
                       return Reflect.set(t, k, v, r);
                     }}
                   }});
                   let out = [];
                   with (proxy) {{
                     // Miss on proxy -> must walk rooted parent env to read `outer`.
                     out.push(outer);
                     // Hit + compound assignment + object value write + method call.
                     count += 5;
                     tag = {{ nested: 'alive' }};
                     out.push(String(count));
                     out.push(tag.nested);
                     out.push(String(bump(41)));
                     out.push(typeof outer);
                   }}
                   return out.join('|');
                 }}
                 run()"
            ),
        )?;
        assert_eq!(value, "outer-ok|15|alive|42|string");
        Ok(())
    }

    /// Object spread (`{ ...src }`), object rest (`const { a, ...rest } = src`),
    /// `Object.assign`, array spread (`[...iter]`), and call-argument spread
    /// (`fn(...iter)`) invoke user getters, setters, or iterator `.next()` hooks
    /// between property reads and writes. When those hooks scavenge/compact the
    /// nursery, every source, target, iterator, and result handle must stay
    /// rooted (ECMA-262 §7.3.24, §13.15.5.1, §20.1.2.1).
    #[test]
    fn spread_rest_and_object_assign_keep_roots_across_collecting_getters_and_iterators()
    -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "function makeSource(tag) {{
                   return {{
                     get a() {{ {ALLOCATE} return tag + '-a'; }},
                     get b() {{ {ALLOCATE} return tag + '-b'; }},
                     get c() {{ {ALLOCATE} return tag + '-c'; }}
                   }};
                 }}
                 function makeIter(prefix) {{
                   let idx = 0;
                   return {{
                     [Symbol.iterator]() {{ return this; }},
                     next() {{
                       {ALLOCATE}
                       if (idx < 3) {{ return {{ done: false, value: prefix + (idx++) }}; }}
                       return {{ done: true, value: undefined }};
                     }}
                   }};
                 }}
                 const spread = {{ ...makeSource('s') }};
                 const {{ a: omitted, ...rest }} = makeSource('r');
                 const assigned = Object.assign({{ base: 'ok' }}, makeSource('x'), makeSource('y'));
                 const arr = [...makeIter('m')];
                 const joinArgs = (...xs) => xs.join(',');
                 const called = joinArgs(...makeIter('n'));
                 [
                   spread.a + ':' + spread.b + ':' + spread.c,
                   omitted + ':' + ('a' in rest) + ':' + rest.b + ':' + rest.c,
                   assigned.base + ':' + assigned.a + ':' + assigned.c,
                   arr.join(','),
                   called
                 ].join('|')"
            ),
        )?;
        assert_eq!(
            value,
            "s-a:s-b:s-c|r-a:false:r-b:r-c|ok:y-a:y-c|m0,m1,m2|n0,n1,n2"
        );
        Ok(())
    }

    /// `Map` and `Set` lazy hash indexing preserves ECMA-262 §24.1–§24.2
    /// `SameValueZero` lookup semantics across strings (including lone
    /// surrogates), `-0`/`+0`/`NaN`, `BigInt`, `Symbol`, heap object keys
    /// relocated by minor/major GC, deletions, re-insertions, and `clear()`.
    #[test]
    fn map_and_set_hash_index_handles_large_collections_deletes_clear_and_gc_relocation()
    -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            &format!(
                "const m = new Map();
                 const s = new Set();
                 const objs = [];
                 for (let k = 0; k < 200; k += 1) {{
                   const key = 'url-' + k;
                   m.set(key, k);
                   s.add(key);
                 }}
                 for (let k = 0; k < 40; k += 1) {{
                   const obj = {{ id: k }};
                   objs.push(obj);
                   m.set(obj, 'obj-' + k);
                   s.add(obj);
                 }}
                 const sym = Symbol('k');
                 m.set(-0, 'zero');
                 m.set(NaN, 'nan');
                 m.set(42n, 'big');
                 m.set(sym, 'sym');
                 m.set('\\uD800', 'hi-surr');
                 m.set('\\uD801', 'hi-surr-2');
                 // Trigger moving nursery collections so object pointers relocate.
                 {ALLOCATE}
                 const beforeDel = [
                   m.get('url-199'),
                   s.has('url-0'),
                   m.get(objs[0]),
                   m.get(objs[39]),
                   s.has(objs[17]),
                   m.get(0),
                   m.get(NaN),
                   m.get(42n),
                   m.get(sym),
                   m.get('\\uD800'),
                   m.get('\\uD801'),
                   m.size
                 ].join(',');
                 m.delete('url-50');
                 m.delete(objs[10]);
                 s.delete('url-50');
                 s.delete(objs[10]);
                 const afterDel = [
                   m.has('url-50'),
                   m.has(objs[10]),
                   s.has('url-50'),
                   s.has(objs[10]),
                   m.size
                 ].join(',');
                 m.set('url-50', 999);
                 const readded = m.get('url-50');
                 m.clear();
                 s.clear();
                 m.set('fresh', 1);
                 [beforeDel, afterDel, readded, m.size, s.size, m.get('fresh')].join('|')"
            ),
        )?;
        assert_eq!(
            value,
            "199,true,obj-0,obj-39,true,zero,nan,big,sym,hi-surr,hi-surr-2,246|false,false,false,false,244|999|1|0|1"
        );
        Ok(())
    }

    /// Zero-allocation string `===` matches ECMA-262 §6.1.4 & §7.2.15 across
    /// ASCII, multi-byte UTF-8, lazily-cached `code_units`, and unpaired surrogates.
    #[test]
    fn strict_eq_handles_ascii_unicode_cached_units_and_lone_surrogates() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            r#"
            const a1 = "hello-" + "world";
            const a2 = "hello-world";
            const u1 = "caf\u00e9-\u{1F680}";
            const u2 = "caf\u00e9-" + "\u{1F680}";
            // Force code_units caching on u1 only to exercise mixed fast/units comparison.
            void u1.charCodeAt(0);
            const s1 = "\uD800";
            const s2 = "\uD800";
            const s3 = "\uD801";
            // Boxed String wrapper objects must compare by identity, never by primitive text (ECMA-262 §7.2.15).
            const w1 = new String("abc");
            const w2 = new String("abc");
            const m = new Map();
            const s = new Set();
            for (let i = 0; i < 24; i++) {
              m.set("k" + i, i);
              s.add("k" + i);
            }
            m.set("abc", "prim");
            m.set(w1, "box1");
            m.set(w2, "box2");
            s.add("abc");
            s.add(w1);
            [
              a1 === a2,
              u1 === u2,
              u1 === a1,
              s1 === s2,
              s1 === s3,
              w1 === "abc",
              "abc" === w1,
              w1 === w2,
              w1 === w1,
              m.get("abc"),
              m.get(w1),
              m.get(w2),
              s.has("abc"),
              s.has(w1),
              s.has(w2),
            ].join(",")
            "#,
        )?;
        assert_eq!(
            value,
            "true,true,false,true,false,false,false,false,true,prim,box1,box2,true,true,false"
        );
        Ok(())
    }

    /// Wall-clock `eval_deadline` bounds a single runaway script execution
    /// (such as an interaction-probe click handler) cleanly with
    /// `VmError::BudgetExceeded` without hanging for the full instruction budget.
    #[test]
    fn eval_deadline_interrupts_runaway_loop() -> Result<(), VmError> {
        let mut realm = realm()?;
        let past = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(1))
            .unwrap_or_else(std::time::Instant::now);
        realm.set_eval_deadline(Some(past));
        let outcome = realm.eval("let n = 0; for (let i = 0; i < 100000; i++) { n += i; } n");
        assert!(
            matches!(&outcome, Err(VmError::Host(msg)) if msg.contains("deadline")),
            "expected deadline Host error, got {outcome:?}"
        );
        realm.set_eval_deadline(None);
        assert_eq!(eval(&mut realm, "1 + 2")?, "3");
        Ok(())
    }

    /// Spec: WHATWG HTML §8.1.7.2 & §8.6 — `next_wake_deadline_ms` returns
    /// `None` when idle, the earliest pending timer deadline, or `Some(now)`
    /// immediately when `requestAnimationFrame` is queued.
    #[test]
    fn next_wake_deadline_ms_tracks_timers_and_animation_frames() -> Result<(), VmError> {
        let mut realm = realm()?;
        assert_eq!(realm.next_wake_deadline_ms(10.0), None);
        realm.eval("setTimeout(() => {}, 50);")?;
        assert_eq!(realm.next_wake_deadline_ms(10.0), Some(50.0));
        realm.eval("requestAnimationFrame(() => {});")?;
        assert_eq!(realm.next_wake_deadline_ms(10.0), Some(10.0));
        let (frames, _) = realm.run_rendering_update(10.0)?;
        assert_eq!(frames, 1);
        assert_eq!(realm.next_wake_deadline_ms(10.0), Some(50.0));
        let outcome = realm.run_due_timers(50)?;
        assert_eq!(outcome.fired, 1);
        assert_eq!(realm.next_wake_deadline_ms(50.0), None);
        Ok(())
    }

    /// Spec: W3C Cooperative Scheduling of Background Tasks §§4–6 —
    /// `requestIdleCallback`, `cancelIdleCallback`, and `IdleDeadline`
    /// (`didTimeout`, bounded `timeRemaining()`, ordering after due timers,
    /// and deferring reentrant registrations to the next pump).
    #[test]
    fn request_idle_callback_schedules_cancels_and_reports_deadlines() -> Result<(), VmError> {
        let mut realm = realm()?;
        eval(
            &mut realm,
            r"
            var log = [];
            var ctorThrows = false;
            try { new IdleDeadline(); } catch (e) { ctorThrows = e instanceof TypeError; }
            var badThisThrows = false;
            try { Object.getOwnPropertyDescriptor(IdleDeadline.prototype, 'didTimeout').get.call({}); }
            catch (e) { badThisThrows = e instanceof TypeError; }
            var c1 = requestIdleCallback(function (d) {
              'use strict';
              var r = d.timeRemaining();
              log.push('i1:' + (this === undefined) + ':' + (d instanceof IdleDeadline) + ':' + d.didTimeout + ':' + (r > 0 && r <= 50));
              requestIdleCallback(function (d2) {
                log.push('reentrant:' + d2.didTimeout);
              });
            });
            var c2 = requestIdleCallback(function () { log.push('cancelled'); });
            cancelIdleCallback(c2);
            setTimeout(function () { log.push('timer0'); }, 0);
            ",
        )?;
        assert_eq!(realm.next_wake_deadline_ms(0.0), Some(0.0));
        let first = realm.run_due_timers(0)?;
        assert_eq!(first.errors, Vec::<String>::new());
        assert_eq!(first.fired, 2);
        // Reentrant idle callback must be deferred to the next pump, not fired in the first.
        assert_eq!(
            eval(
                &mut realm,
                "ctorThrows + ',' + badThisThrows + '|' + log.join(',')"
            )?,
            "true,true|timer0,i1:true:true:false:true"
        );
        // Schedule a timed-out idle callback before advancing clock past its timeout.
        eval(
            &mut realm,
            r"
            requestIdleCallback(function (d) {
              log.push('timedout:' + d.didTimeout + ':' + d.timeRemaining());
            }, { timeout: 25 });
            ",
        )?;
        let second = realm.run_due_timers(100)?;
        assert_eq!(second.errors, Vec::<String>::new());
        assert_eq!(second.fired, 2);
        assert_eq!(
            eval(&mut realm, "log.join(',')")?,
            "timer0,i1:true:true:false:true,reentrant:false,timedout:true:0"
        );
        assert_eq!(realm.next_wake_deadline_ms(100.0), None);
        Ok(())
    }

    /// Spec: ECMA-262 §10.4.2 (Array exotic objects) & SPEC §9 (write barriers
    /// and snapshot codec) — verifies hybrid dense/sparse `ElementTable` across
    /// dense growth absorbing sparse keys, holes, deletion, sparse reverse/forward
    /// jumps, length truncation, moving GC, and snapshot round-trip; also verifies
    /// O(1) `mutate_cell_field` property stores (`push_data`/`def_val`/`defineProperty`)
    /// preserve old->young generational write barriers across minor GC.
    #[test]
    fn hybrid_element_table_and_o1_property_barriers_survive_gc_and_snapshot() -> Result<(), VmError>
    {
        let mut vm = realm()?;
        let out = eval(
            &mut vm,
            r"
            // 1. Hybrid dense + sparse ElementTable: sparse key absorbed when dense grows past it.
            var a = [10, 20, 30];
            a[80] = { tag: 'absorbed' };
            a[200000] = { tag: 'far-sparse' };
            for (var i = 3; i < 80; i++) a[i] = i;
            delete a[2];
            var has2 = 2 in a;
            var has80 = 80 in a;
            var hasFar = 200000 in a;
            var lastBeforeFar = a.findLastIndex(function (v, idx) { return idx < 100 && v !== undefined; });
            var firstAfter1 = a.indexOf(3);
            var keysTail = Object.keys(a).slice(-3).join(',');

            // 2. O(1) mutate_cell_field property barriers across old->young + minor GC.
            var holder = {};
            for (var k = 0; k < 200; k++) {
              Object.defineProperty(holder, 'p' + k, {
                value: { n: k },
                writable: true,
                enumerable: true,
                configurable: true,
              });
            }
            // Force minor GCs so `holder` promotes to old space, then write fresh young objects.
            for (var g = 0; g < 1200; g++) ({ junk: g, s: 'x' + g });
            holder.p0 = { n: 9001 };
            holder.fresh = { n: 9002 };
            Object.defineProperty(holder, 'p1', { value: { n: 9003 } });
            for (var g2 = 0; g2 < 1200; g2++) ({ junk: g2, s: 'y' + g2 });

            [
              has2, has80, hasFar, a[80].tag, a[200000].tag,
              lastBeforeFar, firstAfter1, keysTail,
              holder.p0.n, holder.p1.n, holder.fresh.n, holder.p199.n
            ].join('|')
            ",
        )?;
        assert_eq!(
            out,
            "false|true|true|absorbed|far-sparse|80|3|79,80,200000|9001|9003|9002|199"
        );
        // 3. Snapshot round-trip preserves both dense and sparse elements and O(1)-stored properties.
        let image = vm.snapshot()?;
        let mut restored = realm()?;
        restored.restore(&image)?;
        let restored_out = eval(
            &mut restored,
            "[(2 in a), a[0], a[79], a[80].tag, a[200000].tag, a.length, holder.p0.n, holder.fresh.n].join('|')",
        )?;
        assert_eq!(
            restored_out,
            "false|10|79|absorbed|far-sparse|200001|9001|9002"
        );
        Ok(())
    }

    /// Spec: ECMA-262 §13.5.1.2 (`delete` UnaryExpression) & §13.3.9.1
    /// (`OptionalExpression` evaluation) — optional chains inside `delete`
    /// short-circuit to `true` without evaluating subsequent segments or
    /// throwing `TypeError`, while grouping parentheses `(a?.b).c` end the
    /// optional chain and still throw on nullish bases.
    #[test]
    fn delete_optional_chain_short_circuits_per_ecma262() -> Result<(), VmError> {
        let mut vm = realm()?;
        let out = eval(
            &mut vm,
            r"
            'use strict';
            var sideEffects = 0;
            function bump() { sideEffects++; return 'k'; }
            var n = null;
            var u = undefined;
            var r1 = delete n?.ref;
            var r2 = delete u?.a.b.c;
            var r3 = delete n?.[bump()];
            var r4 = delete (n?.ref);
            var parenThrew = false;
            try { delete (n?.a).b; } catch (e) { parenThrew = e instanceof TypeError; }
            var box = { props: { ref: 42, keep: 1 } };
            var r5 = delete box.props?.ref;
            var holder = {
                target: { x: 7, y: 8 },
                getTarget() { return this.target; }
            };
            var r6 = delete holder?.getTarget().x;
            var r7 = delete n?.getTarget().x;
            [
                r1, r2, r3, r4, sideEffects, parenThrew,
                r5, ('ref' in box.props), box.props.keep,
                r6, ('x' in holder.target), holder.target.y, r7
            ].join('|')
            ",
        )?;
        assert_eq!(
            out,
            "true|true|true|true|0|true|true|false|1|true|false|8|true"
        );
        Ok(())
    }

    /// Spec: ECMA-262 §10.4.5.8, §10.4.5.9, & §23.2.4.1 — fast-path numeric
    /// `TypedArray` element reads/writes preserve `-0` indexing, clamping,
    /// `BigInt64Array`, out-of-bounds, detached-buffer, and side-effecting
    /// `valueOf` conversion ordering semantics.
    #[test]
    fn typed_array_fast_indexed_get_and_set_preserve_ecma262_semantics() -> Result<(), VmError> {
        let mut vm = realm()?;
        let out = eval(
            &mut vm,
            r"
            'use strict';
            var u8 = new Uint8Array([10, 20, 30]);
            var negZero = -0;
            u8[negZero] = 99;
            u8[1] = 257;
            u8[99] = 5;
            var clamped = new Uint8ClampedArray(2);
            clamped[0] = 300;
            clamped[1] = -5;
            var i32 = new Int32Array(2);
            i32[0] = -42;
            var b64 = new BigInt64Array(1);
            b64[0] = 1234567890123n;
            var gcView = new Uint8Array(4);
            gcView[0] = {
                valueOf() {
                    for (var g = 0; g < 1500; g++) ({ junk: g, s: 'gc' + g });
                    return 77;
                }
            };
            var ab = new ArrayBuffer(4);
            var view = new Uint8Array(ab);
            view[0] = 7;
            var converted = 0;
            view[0] = { valueOf() { converted++; ab.transfer(); return 55; } };
            var afterDetach = view[0];
            view[0] = 88;
            [
                u8[0], u8[1], u8[2], String(u8[99]), String(u8[-1]),
                clamped[0], clamped[1], i32[0], String(b64[0]),
                gcView[0], converted, String(afterDetach), String(view[0])
            ].join('|')
            ",
        )?;
        assert_eq!(
            out,
            "99|1|30|undefined|undefined|255|0|-42|1234567890123|77|1|undefined|undefined"
        );
        Ok(())
    }
}
