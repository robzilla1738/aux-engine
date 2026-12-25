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
    /// The `IndexedDB` host of the same document, bound to the same storage
    /// key; `None` where the document may not use storage.
    fn indexed_db(&mut self) -> Option<Box<dyn crate::IdbHost>> {
        None
    }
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

    /// A control's value after value sanitization (WHATWG HTML §4.10.5.1).
    fn sanitized_control_value(&mut self, handle: u64) -> Result<String, DomHostError> {
        self.control_value(handle)
    }

    /// Whether `handle` is a form control disabled by its own attribute or a
    /// `fieldset` (WHATWG HTML §4.10.18.5).
    fn disabled_control(&mut self, _handle: u64) -> Result<bool, DomHostError> {
        Ok(false)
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

    /// The §5.6 "insert node into range" validity steps that must run before
    /// `node` — a node of a *different* document than the range's — is adopted:
    /// the start-container checks and ensure-pre-insertion validity against
    /// the prospective parent and reference child. The binding calls this only
    /// when the documents differ, then adopts and calls
    /// [`Self::range_insert_node`]; a failing check leaves both trees
    /// unchanged. A host without multiple documents never receives the call,
    /// so the default refuses rather than skipping the validation.
    fn range_insert_node_pre_check(&mut self, range: u64, node: u64) -> Result<(), DomHostError> {
        let _ = (range, node);
        Err(DomHostError::NotSupported(String::from(
            "cross-document Range.insertNode is not supported by this host",
        )))
    }

    /// `Range.surroundContents(newParent)`, §5.6.
    fn range_surround_contents(&mut self, range: u64, new_parent: u64) -> Result<(), DomHostError>;

    /// The §5.6 `surroundContents` steps 1–2 (partial-containment and parent
    /// kind checks) for a `new_parent` of a *different* document than the
    /// range's, validated before anything is extracted or adopted. The binding
    /// composes the remaining steps from the host's own primitives; a host
    /// without multiple documents never receives the call, so the default
    /// refuses rather than skipping the validation.
    fn range_surround_contents_pre_check(
        &mut self,
        range: u64,
        new_parent: u64,
    ) -> Result<(), DomHostError> {
        let _ = (range, new_parent);
        Err(DomHostError::NotSupported(String::from(
            "cross-document Range.surroundContents is not supported by this host",
        )))
    }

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

    /// The viewport of the document that owns `element`: the frame's content
    /// box for a nested document (CSSOM View §6, `clientWidth` of the root
    /// element).
    ///
    /// # Errors
    /// Returns the host's cascade or layout failure.
    fn element_viewport_size(&mut self, _element: u64) -> Result<(f64, f64), DomHostError> {
        Ok(self.viewport_size())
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

    /// The node a pointer at the viewport point `(x, y)` is over, inside shadow
    /// trees too: the same hit test as `elementFromPoint`, before retargeting.
    ///
    /// # Errors
    /// Returns a host error when the document cannot be laid out.
    fn input_target_at(&mut self, _x: f64, _y: f64) -> Result<Option<u64>, DomHostError> {
        Ok(None)
    }

    /// Records that `form`'s `submit` event was not canceled.
    fn accept_submission(&mut self, _form: u64) {}

    /// The form [`Self::accept_submission`] last recorded, once.
    fn take_accepted_submission(&mut self) -> Option<u64> {
        None
    }

    /// The window's activation state, `(sticky, transient)`: whether a person
    /// has ever interacted with it and whether they just did (HTML §6.4.2).
    fn user_activation(&self) -> (bool, bool) {
        (false, false)
    }

    /// Version of the tree that holds `scope`, for live-collection snapshots.
    ///
    /// Two equal versions mean that no node was linked or unlinked and no
    /// attribute changed in that document in between, so the members of a
    /// collection over it and their `id`/`name` are unchanged. `0` means
    /// unknown: nothing may be cached.
    fn dom_tree_version(&self, _scope: u64) -> u64 {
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

    /// `SVGSVGElement.setCurrentTime(seconds)`: seeks the SMIL timeline
    /// (SVG 2, `SVGSVGElement` interface).
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_set_current_time(&mut self, _svg: u64, _seconds: f64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
    }

    /// `SVGSVGElement.getCurrentTime()`, in seconds.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_current_time(&mut self, _svg: u64) -> Result<f64, DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
    }

    /// `SVGSVGElement.pauseAnimations()` / `unpauseAnimations()`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_pause_animations(&mut self, _svg: u64, _paused: bool) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
    }

    /// `SVGSVGElement.animationsPaused()`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_animations_paused(&mut self, _svg: u64) -> Result<bool, DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
    }

    /// `SVGAnimationElement.beginElementAt(offset)` (SMIL Animation §3.7.1):
    /// adds a begin instance time at now + `offset_ms`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_animation_begin(&mut self, _element: u64, _offset_ms: f64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
    }

    /// `SVGAnimationElement.endElementAt(offset)`.
    ///
    /// # Errors
    /// Returns `NotSupported` when the host has no SMIL timeline.
    fn svg_animation_end(&mut self, _element: u64, _offset_ms: f64) -> Result<(), DomHostError> {
        Err(DomHostError::NotSupported("no SMIL timeline".to_owned()))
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
