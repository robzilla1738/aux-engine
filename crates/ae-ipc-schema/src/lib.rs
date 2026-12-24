#![forbid(unsafe_code)]

//! Versioned, bounds-checked, total binary wire protocol shared between
//! `ae-kernel` and sandboxed child processes.
//!
//! # Versioning
//!
//! Every frame header carries the sender's [`PROTOCOL_VERSION`]. The three
//! handshake messages (`Hello`, `HelloAck`, `Reject`) are decoded **regardless**
//! of the header version so that peers built from different revisions can
//! disagree explicitly instead of failing on a tag they cannot see:
//!
//! 1. `kernel -> renderer   Hello { min_version, max_version }`
//! 2. `renderer -> kernel   HelloAck { accepted_version }` — an overlapping
//!    version, clamped into the renderer's own supported range
//! 3. `renderer -> kernel   Reject { min_version, max_version }` — no overlap;
//!    the renderer then exits with [`PROTOCOL_MISMATCH_EXIT`] and performs no
//!    document work.
//!
//! A version is only usable when both ranges contain it. Every non-handshake
//! message must carry the negotiated version or decoding fails with
//! [`WireError::UnsupportedVersion`], so a half-negotiated session cannot
//! silently interpret mismatched payloads.
//!
//! The version is therefore raised whenever the layout of an existing payload
//! changes, so that builds that disagree on a layout refuse each other at the
//! handshake instead of misreading one another. Version 6 changed the layouts
//! of `LoadDocumentShm`, `DestroyView`, `DocumentState` and the answer lists,
//! added the bulk messages, the loader endpoint attachment, and the
//! same-document session-history position and traversal delta.
//!
//! # Bounds
//!
//! One transport frame is capped at [`MAX_MESSAGE_BYTES`]; one logical message at
//! [`MAX_BULK_BYTES`]. A longer command travels in sealed shared memory announced
//! by [`KernelToRenderer::BulkCommand`]; a longer answer is streamed as a
//! [`RendererToKernel::BulkBegin`] and [`RendererToKernel::BulkChunk`]s. Either
//! way the receiver decodes the whole message with the same total decoder. Strings
//! and frame chunks have their own caps. A frame's pixels travel as a
//! [`RendererToKernel::FrameHeader`] followed by exactly `chunks`
//! [`RendererToKernel::FrameChunk`] messages, each below [`MAX_CHUNK_BYTES`], so
//! a receiver can reassemble without trusting the sender's byte counts.

use std::fmt;

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};

/// Generated `.aeidl` wire codecs, endpoint traits, and trace decoders.
pub mod generated;
mod legacy_bridge;

/// Legacy protocol version accepted from peers that predate negotiation.
///
/// A v1 peer opens with `InitRenderer` and never sends `Hello`, so the version is
/// inferred from the first message instead of negotiated. v1 carries only the
/// lifecycle messages (no views, documents or frames).
pub const PROTOCOL_LEGACY_VERSION: u16 = 1;

/// Lowest protocol version this revision can speak.
pub const PROTOCOL_MIN_VERSION: u16 = 6;

/// Highest protocol version this revision can speak.
pub const PROTOCOL_MAX_VERSION: u16 = 6;

/// Version written into every outbound frame header.
pub const PROTOCOL_VERSION: u16 = PROTOCOL_MAX_VERSION;

/// Process exit code used when no protocol version is shared.
///
/// Distinct from a plain `1` failure so a supervisor can classify the exit
/// without parsing stderr.
pub const PROTOCOL_MISMATCH_EXIT: u8 = 3;

/// Maximum serialized message frame length accepted over control channels (1 MiB).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Largest encoded answer a renderer sends as one frame; a longer one is streamed.
///
/// Leaves room for a full [`MAX_CHUNK_BYTES`] payload plus its own header.
pub const MAX_INLINE_ANSWER_BYTES: usize = 128 * 1024;

/// Longest URL either side may name (2 MiB).
pub const MAX_URL_BYTES: usize = generated::legacy_v5::MAX_URL_BYTES;

/// Largest logical message, document or text value (512 MiB).
pub const MAX_BULK_BYTES: usize = generated::legacy_v5::MAX_BULK_BYTES;

/// Maximum UTF-8 byte length of a single short string field (site, element id).
pub const MAX_STRING_BYTES: usize = 4096;

/// Largest markup sent inline by `LoadDocument` (256 KiB); longer markup uses
/// `LoadDocumentShm`.
pub const MAX_HTML_BYTES: usize = 256 * 1024;

/// Maximum brokered font bundle carried over read-only shared memory (`AttachFonts`, 64 MiB).
pub const MAX_FONT_SHM_BYTES: usize = 64 * 1024 * 1024;

/// Maximum focus stops one scan may report.
pub const MAX_FOCUS_STOPS: usize = generated::legacy_v5::MAX_FOCUS_STOPS;

/// Maximum accessibility nodes one scan may report.
pub const MAX_A11Y_NODES: usize = generated::legacy_v5::MAX_A11Y_NODES;

/// Maximum UTF-8 bytes carried per accessibility name or description.
pub const MAX_A11Y_TEXT_BYTES: usize = generated::legacy_v5::MAX_A11Y_TEXT_BYTES;

/// Maximum text matches one find query may report.
pub const MAX_FIND_MATCHES: usize = generated::legacy_v5::MAX_FIND_MATCHES;

/// Maximum damage rectangles one ringed frame may report.
pub const MAX_RING_DAMAGE: usize = 8;

/// Maximum payload of one `FrameChunk` (64 KiB).
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum reassembled pixel payload for one frame (256 MiB, covering 5K and 8K RGBA frames).
pub const MAX_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Queue bound for the commands of one view parked in a renderer while a task
/// runs.
///
/// A renderer that already holds this many undelivered commands for a view
/// answers `Error { code: QueueFull }` for the next one, naming its request,
/// instead of growing. A renderer holds as many views as its site has tabs, so
/// the bound is per view.
pub const MAX_PENDING_COMMANDS: usize = 64;

/// Why the kernel is asking a renderer to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// User closed the view; nothing to recover.
    Clean,
    /// Kernel replaces this process; a fresh one takes over.
    Restart,
    /// Kernel is going away.
    ParentExit,
    /// The renderer broke the protocol or lost its site lock.
    ProtocolViolation,
}

/// Stable renderer-side failure codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// A message arrived in a state that forbids it.
    UnexpectedMessage,
    /// `view` is not live in this renderer.
    UnknownView,
    /// `FrameHeader.chunks` exceeds what [`MAX_FRAME_BYTES`] allows.
    TooManyChunks,
    /// A chunk index or frame sequence arrived out of order.
    SequenceMismatch,
    /// Layout, paint or raster rejected the document.
    RenderFailed,
    /// The answer or document exceeded [`MAX_BULK_BYTES`].
    PayloadTooLarge,
    /// The task was cancelled before it finished.
    Cancelled,
    /// A command could not be parked in the bounded queue.
    QueueFull,
    /// The command names a generation or navigation the view has left.
    StaleGeneration,
}

/// What a pointer message does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    /// Primary button pressed.
    Down,
    /// Primary button released.
    Up,
    /// Pointer moved with no button held.
    Move,
    /// Wheel or trackpad scroll by a delta.
    Wheel,
}

/// Key transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Key pressed.
    Down,
    /// Key released.
    Up,
}

/// IME composition step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeKind {
    /// Marked (uncommitted) text changed.
    Preedit,
    /// Marked text became committed text.
    Commit,
    /// Composition abandoned.
    Cancel,
}

/// Pixel layout of a produced frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// sRGB-encoded, straight-alpha RGBA8888, rows top-down.
    Rgba8,
}

/// Renderer-side generation of one view.
///
/// A view id never restarts at the same generation, so a frame produced for a
/// previous document can be recognised after a reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ViewId(u64);

impl ViewId {
    /// Creates a view generation from a non-zero raw id.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// Raw identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Kernel-assigned navigation identifier, monotonic per session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavId(u64);

impl NavId {
    /// Creates a navigation id.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Kernel-assigned cancellable task (one document load or one scripted tick).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TaskId(u64);

impl TaskId {
    /// First task id a session uses.
    pub const FIRST: Self = Self(1);

    /// Creates a task id from a non-zero raw id.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// Raw identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Renderer-produced frame sequence, monotonic for one `(view, nav)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameSeq(u64);

impl FrameSeq {
    /// Sentinel meaning "no frame accepted yet".
    pub const ZERO: Self = Self(0);

    /// First sequence a document produces.
    pub const FIRST: Self = Self(1);

    /// Creates a frame sequence from a non-zero raw id.
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 { None } else { Some(Self(raw)) }
    }

    /// Raw identifier.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Next sequence value, saturating at `u64::MAX`.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Damage rectangle in device pixels, relative to the frame origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width; zero means nothing to repaint.
    pub width: u32,
    /// Height.
    pub height: u32,
}

impl DamageRect {
    /// Full-frame damage for `width` x `height`.
    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Whether the rectangle covers no pixels.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// One flattened accessible node reported by a child renderer.
///
/// The tree shape is carried in preorder (parents precede descendants), with
/// bounds in the owning frame's own CSS viewport pixels. `dom_id` is the
/// element's `id` attribute when it has one, for host selection models that
/// still address shadow nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct A11yNode {
    /// Snapshot node id, unique within the child's tree.
    pub id: u32,
    /// ARIA/HTML-AAM role name (`Role::name()`), e.g. `"button"`.
    pub role: String,
    /// Heading level for `"heading"` roles, otherwise zero.
    pub level: u8,
    /// Computed `AccName` accessible name.
    pub name: String,
    /// Computed accessible description.
    pub description: String,
    /// Element `id` attribute, empty when absent.
    pub dom_id: String,
    /// Child-owned element handle, zero when the node has no live DOM slot.
    pub handle: u64,
    /// Whether this node is the active keyboard focus target.
    pub focused: bool,
    /// Border box left edge in frame CSS pixels.
    pub x: f32,
    /// Border box top edge in frame CSS pixels.
    pub y: f32,
    /// Border box width in frame CSS pixels.
    pub width: f32,
    /// Border box height in frame CSS pixels.
    pub height: f32,
}

/// One sequential focus stop reported by a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusStop {
    /// Opaque local stop id used by the kernel focus ring.
    pub id: u32,
    /// Child-owned element handle for the focusable element.
    pub handle: u64,
    /// Focus label (`tag#id`) for receipts and host addressing.
    pub label: String,
}

/// One frame's child-authored document state.
///
/// Every field is read from the live document inside the sandboxed child; the
/// host never answers these queries from its shadow copy.
// The wire DTO mirrors each child-facing state flag explicitly; keeping them
// separate is the protocol contract rather than an internal state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentState {
    /// Viewport scroll offset x in CSS pixels.
    pub scroll_x: i32,
    /// Viewport scroll offset y in CSS pixels.
    pub scroll_y: i32,
    /// Focused element handle, when focus is on an element.
    pub focused_handle: Option<u64>,
    /// Focused element `id`, empty when absent.
    pub focused_id: String,
    /// Lowercase local name of the focused element, empty when none.
    pub focused_tag: String,
    /// Lowercase `type` for an `<input>`, otherwise empty.
    pub focused_input_type: String,
    /// Whether the focused element is inside a link with an `href`.
    pub focused_has_link: bool,
    /// Whether the focused element is a password input.
    pub focused_is_password: bool,
    /// Whether the focused element accepts text entry.
    pub focused_is_text_entry: bool,
    /// Whether the focused element is editable.
    pub focused_is_editable: bool,
    /// Whether the document selection covers any text.
    ///
    /// The text itself, like the focused control's value, has no size bound and
    /// is read on demand with [`DomOp::ReadText`].
    pub has_selected_text: bool,
    /// Text fragments overlapped by the selection.
    pub selected_fragments: u16,
    /// Hovered element handle, when any.
    pub hovered_handle: Option<u64>,
    /// Whether any DOM-tracked transitions are active.
    pub active_transitions: bool,
    /// Whether CSS transition or animation events are pending.
    pub pending_animation_events: bool,
    /// Earliest wake deadline for timers/animations relative to the query clock.
    pub next_wake_deadline_ms: Option<i64>,
    /// Document title text, empty when absent.
    pub title: String,
    /// Current index in the same-document session history stack.
    pub history_index: u32,
    /// Number of entries in the same-document session history stack.
    pub history_length: u32,
}

/// Focus operation sent to the child document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusAction {
    /// Clear focus in this frame.
    None,
    /// Focus the element named by a child handle.
    Handle(u64),
    /// Focus the first element with this `id`.
    ElementId(String),
    /// Record keyboard-vs-pointer focus modality.
    SetVisible(bool),
}

/// Selection operation executed inside the child document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionOp {
    /// Clear the document selection.
    Clear,
    /// Select all visible text in the document.
    SelectAllText,
    /// Select a UTF-16 range in the first text child of `#element_id` and copy it.
    SelectTextById {
        /// Element id.
        element_id: String,
        /// Range start in UTF-16 code units.
        start: u32,
        /// Range end in UTF-16 code units.
        end: u32,
    },
    /// Set the selection to a UTF-16 range inside one text node handle.
    SetRange {
        /// Child text node handle.
        handle: u64,
        /// Range start in UTF-16 code units.
        start: u32,
        /// Range end in UTF-16 code units.
        end: u32,
    },
    /// Select from the first text descendant of `start_handle` to the last
    /// filled text descendant of `end_handle`.
    DragRange {
        /// Anchor element handle.
        start_handle: u64,
        /// Focus element handle.
        end_handle: u64,
    },
    /// Select all text under one element handle.
    SelectElementText {
        /// Element handle.
        handle: u64,
    },
    /// Extract the current selection text without changing it.
    Extract,
}

/// Selection operation answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionReport {
    /// Whether the selection changed (or a copy succeeded for copy ops).
    pub changed: bool,
    /// Extracted selection text, for the operations that copy or extract it.
    pub selected_text: String,
    /// Copied text, empty except for copy operations.
    pub copied_text: String,
    /// Layout text fragments overlapped by the selection.
    pub highlighted_fragments: u16,
}

/// Geometry query evaluated against the child's live layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeometryQuery {
    /// Look up by child element/node handle.
    Handle(u64),
    /// Look up the first element with this `id`.
    ElementId(String),
    /// Resolve a `#fragment` target (`id` then `<a name>`).
    FragmentTarget(String),
}

/// Bounding box answer in frame CSS pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct GeometryReport {
    /// Whether the queried node exists and has a box.
    pub found: bool,
    /// Resolved child handle, zero when not found.
    pub handle: u64,
    /// Box left.
    pub x: f32,
    /// Box top.
    pub y: f32,
    /// Box width.
    pub width: f32,
    /// Box height.
    pub height: f32,
}

/// Target of an activation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationTarget {
    /// Run click activation behavior for one child element handle.
    Handle(u64),
    /// Run implicit form submission for the focused element.
    FocusedForm,
}

/// What activating a target produced inside the child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationResult {
    /// Nothing navigable happened.
    None,
    /// A checkbox/radio control toggled.
    Toggled,
    /// A link asked to navigate.
    Link {
        /// Raw `href` attribute value.
        href: String,
        /// Optional `target` attribute value.
        target: Option<String>,
    },
    /// A form submission was produced.
    Form {
        /// Resolved action URL.
        action: String,
        /// 0 = GET, 1 = POST.
        method: u8,
        /// 0 = urlencoded, 1 = text/plain, 2 = multipart unsupported.
        encoding: u8,
        /// Encoded request body for POST forms.
        body: Option<Vec<u8>>,
    },
}

/// A script-requested navigation drained from the child realm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingNavigation {
    /// Target URL (or current URL for reload).
    pub url: String,
    /// Whether `location.replace` requested replacing the current entry.
    pub replace: bool,
    /// Whether `location.reload` requested a reload.
    pub reload: bool,
    /// Nonzero when `history.back`/`forward`/`go` crosses this document's stack.
    pub history_delta: i32,
}

/// One contenteditable edit command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditableOp {
    /// Insert text at the focused editable element's selection.
    InsertText(String),
    /// Delete one scalar before the caret in the focused editable element.
    Backspace,
}

/// Text of unbounded size read from the live document on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSource {
    /// Value of the focused control, or text of the focused element.
    FocusedValue,
    /// Text covered by the document selection.
    Selection,
    /// The document's markup with the live state of its form controls.
    Document,
}

/// One child-authoritative DOM query or command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomOp {
    /// Read the child's current document state.
    State {
        /// Host clock for wake-deadline calculation.
        now_ms: i64,
    },
    /// Move or clear focus inside the child.
    Focus(FocusAction),
    /// Measure a node using the child's live layout.
    Geometry(GeometryQuery),
    /// Change or read the document selection.
    Selection(SelectionOp),
    /// Find case-insensitive matches in rendered text nodes.
    FindText {
        /// Lowercase ASCII query.
        query: String,
    },
    /// Run activation behavior in the child.
    Activate(ActivationTarget),
    /// Write the focused or addressed control value.
    ControlWrite {
        /// Target control handle, or `None` for the focused control.
        handle: Option<u64>,
        /// New value.
        value: String,
        /// Whether to reflect the value into the `value` attribute.
        reflect_attribute: bool,
    },
    /// Edit the focused contenteditable element.
    Editable(EditableOp),
    /// Drain a script-requested location navigation from the child realm.
    TakeNavigation,
    /// Read one text source.
    ReadText(TextSource),
}

/// Answer to one [`DomOp`].
#[derive(Debug, Clone, PartialEq)]
pub enum DomResult {
    /// Document state snapshot.
    State(DocumentState),
    /// Focus result.
    Focus {
        /// Focused element handle after the operation.
        focused: Option<u64>,
        /// Focused element `id` after the operation.
        focused_id: String,
    },
    /// Geometry result.
    Geometry(GeometryReport),
    /// Selection result.
    Selection(SelectionReport),
    /// Text-match result: `(text node handle, start UTF-16, end UTF-16)`.
    Find(Vec<(u64, u32, u32)>),
    /// Activation result.
    Activation(ActivationResult),
    /// Simple mutation acknowledgement.
    Ack {
        /// Whether observable document state changed.
        changed: bool,
    },
    /// Element text after a contenteditable edit, or the text a read named.
    Text {
        /// The text.
        text: String,
    },
    /// A drained script navigation request, when one was pending.
    Navigation {
        /// Pending navigation details.
        pending: Option<PendingNavigation>,
    },
}

/// Messages sent from the trusted browser kernel to a sandboxed renderer.
///
/// `PartialEq` only: several fields are `f32` positions.
#[derive(Debug, Clone, PartialEq)]
pub enum KernelToRenderer {
    /// First message: the version range this kernel speaks.
    Hello {
        /// Lowest version offered.
        min_version: u16,
        /// Highest version offered.
        max_version: u16,
    },
    /// Establishes process identity at the negotiated version.
    InitRenderer {
        /// Kernel-assigned process id.
        process_id: ProcessId,
        /// Negotiated version, echoed for cross-checking.
        protocol_version: u16,
    },
    /// Specializes a pre-warmed spare renderer for exactly one site and partition.
    AssignSite {
        /// Storage partition the site belongs to.
        partition_id: StoragePartitionId,
        /// Site the renderer locks to.
        site: SiteKey,
        /// Kernel-minted capability token for that site.
        capability_token: CapabilityToken,
    },
    /// Opens a new view generation at a device-pixel size.
    CreateView {
        /// Fresh view generation.
        view: ViewId,
        /// Device pixel width.
        width: u32,
        /// Device pixel height.
        height: u32,
        /// Device scale, in thousandths, so 2.0 is `2000`.
        scale_milli: u32,
    },
    /// Drops a view generation and everything it owns in the renderer.
    ///
    /// Idempotent; a view that is already gone is not an error.
    DestroyView {
        /// View generation to drop.
        view: ViewId,
        /// Whether the frame ring stays for the view's next document. `false`
        /// when the view itself is closing.
        keep_ring: bool,
    },
    /// Loads a document into a view and returns one frame.
    LoadDocument {
        /// Target view.
        view: ViewId,
        /// Navigation the frame belongs to.
        nav: NavId,
        /// Cancellable task id.
        task: TaskId,
        /// Request this answer will name.
        request: u64,
        /// Document URL, absolute.
        url: String,
        /// Document markup.
        html: String,
        /// Initial scroll offset in CSS pixels.
        scroll_x: i32,
        /// Initial scroll offset in CSS pixels.
        scroll_y: i32,
        /// Frame sequence the first frame of this document must use.
        ///
        /// Carried explicitly so a view id can survive a document swap without
        /// the kernel mistaking the restarted count for a replay.
        first_frame: u64,
    },
    /// Runs timers and animation clock for `now_ms`, then returns a frame when dirty.
    Tick {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Cancellable task id.
        task: TaskId,
        /// Request this answer will name.
        request: u64,
        /// Host monotonic clock, milliseconds.
        now_ms: u64,
        /// Only advance the animation timeline; do not run timers or callbacks.
        advance_clock_only: bool,
    },
    /// Scrolls a view and returns the resulting frame.
    Scroll {
        /// Target view.
        view: ViewId,
        /// Request this answer will name.
        request: u64,
        /// Absolute scroll offset in CSS pixels.
        x: i32,
        /// Absolute scroll offset in CSS pixels.
        y: i32,
    },
    /// Resizes a view's device-pixel extent.
    Resize {
        /// Target view.
        view: ViewId,
        /// New device pixel width.
        width: u32,
        /// New device pixel height.
        height: u32,
        /// New device scale, in thousandths.
        scale_milli: u32,
    },
    /// Cancels an in-flight task.
    Cancel {
        /// Task to cancel.
        task: TaskId,
    },
    /// Liveness probe echoed back with the same nonce.
    Ping {
        /// Probe nonce.
        nonce: u64,
    },
    /// Requests clean renderer exit.
    Shutdown {
        /// Why the kernel is stopping the renderer.
        reason: ShutdownReason,
    },
    /// Evaluates an expression inside the page realm.
    Eval {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Cancellable task id.
        task: TaskId,
        /// Request this answer will name.
        request: u64,
        /// Source text.
        expr: String,
    },
    /// Hit-tests a viewport point in CSS pixels.
    HitTest {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
        /// Horizontal position.
        x: f32,
        /// Vertical position.
        y: f32,
    },
    /// Enumerates the document's sequential focus stops.
    Focusables {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
    },
    /// Returns the page's rendered text.
    VisibleText {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
    },
    /// Dispatches a pointer event.
    Pointer {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
        /// What the pointer did.
        pointer: PointerKind,
        /// Horizontal position in CSS pixels.
        x: f32,
        /// Vertical position in CSS pixels.
        y: f32,
        /// Horizontal wheel delta.
        dx: f32,
        /// Vertical wheel delta.
        dy: f32,
        /// Button index for `Down`/`Up`.
        button: u8,
        /// Click count for `Down`/`Up`.
        click_count: u8,
        /// Modifier bit set (1 alt, 2 control, 4 meta, 8 shift).
        modifiers: u8,
    },
    /// Dispatches a key transition to the focused element.
    Key {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
        /// Pressed or released.
        key: KeyKind,
        /// DOM `key` value.
        name: String,
        /// DOM `code` value.
        code: String,
        /// Text the key inserts, when printable.
        text: String,
        /// Modifier bit set.
        modifiers: u8,
        /// Whether the key auto-repeated.
        repeat: bool,
    },
    /// Offers the renderer a shared-memory frame ring to map writable.
    AttachRing {
        /// Target view.
        view: ViewId,
        /// POSIX shm name the kernel created, including the leading slash.
        name: String,
        /// Pixel slot size.
        bytes: u32,
    },
    /// The kernel has copied what it needs from `frame`; the slot is free.
    FrameRelease {
        /// Target view.
        view: ViewId,
        /// Frame being released.
        frame: FrameSeq,
    },
    /// Advances an IME composition on the focused element.
    Ime {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
        /// Which composition step.
        ime: ImeKind,
        /// Composition text, empty for `Cancel`.
        text: String,
    },
    /// Reads the document's accessibility tree with element bounds.
    Accessibility {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
    },
    /// Runs one typed document operation against the child's live document.
    Dom {
        /// Target view.
        view: ViewId,
        /// Generation of the document the caller believes is current.
        nav: NavId,
        /// Request this answer will name.
        request: u64,
        /// Operation to perform.
        op: DomOp,
    },
    /// Delivers a host-brokered `AEFB` font bundle over a read-only SHM fd (`R03`).
    AttachFonts {
        /// Exact byte length stored in the accompanying read-only SHM slot.
        bytes: u32,
    },
    /// Hands over the loader endpoint for the next document of `view`, as an
    /// accompanying socket fd that speaks [`generated::loader`].
    ///
    /// The browser binds the endpoint to one document's origin and storage
    /// partition before it sends it. A document without one has no network.
    AttachLoader {
        /// View whose next document owns the endpoint.
        view: ViewId,
        /// That document's `Content-Security-Policy` response headers, joined
        /// with commas; empty when it has none.
        policy: String,
    },
    /// Loads a document whose URL and markup sit in an accompanying read-only SHM fd (`R03`).
    LoadDocumentShm {
        /// Target view.
        view: ViewId,
        /// Navigation generation.
        nav: NavId,
        /// Task identifier for cancellation.
        task: TaskId,
        /// Request identifier echoed by replies.
        request: u64,
        /// UTF-8 byte length of the document URL at the start of the slot.
        url_bytes: u32,
        /// UTF-8 byte length of the markup that follows the URL.
        html_bytes: u32,
        /// Initial horizontal scroll offset.
        scroll_x: i32,
        /// Initial vertical scroll offset.
        scroll_y: i32,
        /// First frame sequence number.
        first_frame: u64,
    },
    /// One command longer than a transport frame, encoded in the sealed shared
    /// memory whose descriptor accompanies this message.
    BulkCommand {
        /// Exact byte length of the encoded command.
        bytes: u32,
    },
}

impl KernelToRenderer {
    /// The request this command opens and the view it addresses, for commands
    /// the renderer answers by request id.
    #[must_use]
    pub const fn request_route(&self) -> Option<(u64, ViewId)> {
        match self {
            Self::LoadDocument { view, request, .. }
            | Self::LoadDocumentShm { view, request, .. }
            | Self::Tick { view, request, .. }
            | Self::Eval { view, request, .. }
            | Self::Scroll { view, request, .. }
            | Self::HitTest { view, request, .. }
            | Self::Focusables { view, request, .. }
            | Self::VisibleText { view, request, .. }
            | Self::Accessibility { view, request, .. }
            | Self::Dom { view, request, .. }
            | Self::Pointer { view, request, .. }
            | Self::Key { view, request, .. }
            | Self::Ime { view, request, .. } => Some((*request, *view)),
            _ => None,
        }
    }

    /// The view this command addresses, if it addresses one.
    #[must_use]
    pub const fn view(&self) -> Option<ViewId> {
        match self {
            Self::CreateView { view, .. }
            | Self::DestroyView { view, .. }
            | Self::LoadDocument { view, .. }
            | Self::LoadDocumentShm { view, .. }
            | Self::Tick { view, .. }
            | Self::Scroll { view, .. }
            | Self::Resize { view, .. }
            | Self::Eval { view, .. }
            | Self::HitTest { view, .. }
            | Self::Focusables { view, .. }
            | Self::VisibleText { view, .. }
            | Self::Pointer { view, .. }
            | Self::Key { view, .. }
            | Self::AttachRing { view, .. }
            | Self::FrameRelease { view, .. }
            | Self::Ime { view, .. }
            | Self::Accessibility { view, .. }
            | Self::Dom { view, .. }
            | Self::AttachLoader { view, .. } => Some(*view),
            Self::Hello { .. }
            | Self::InitRenderer { .. }
            | Self::AssignSite { .. }
            | Self::Cancel { .. }
            | Self::Ping { .. }
            | Self::Shutdown { .. }
            | Self::AttachFonts { .. }
            | Self::BulkCommand { .. } => None,
        }
    }

    /// The cancellable task this command runs, if any.
    #[must_use]
    pub const fn task(&self) -> Option<TaskId> {
        match self {
            Self::LoadDocument { task, .. }
            | Self::LoadDocumentShm { task, .. }
            | Self::Tick { task, .. }
            | Self::Eval { task, .. } => Some(*task),
            _ => None,
        }
    }
}

/// Messages sent from a sandboxed renderer to the browser kernel.
///
/// `PartialEq` only: several fields are `f32` geometry.
#[derive(Debug, Clone, PartialEq)]
pub enum RendererToKernel {
    /// Answer to `Hello`: the version both sides will use.
    HelloAck {
        /// Version chosen from the offered range.
        accepted_version: u16,
    },
    /// Answer to `Hello` when the ranges do not overlap.
    Reject {
        /// Lowest version this renderer can speak.
        min_version: u16,
        /// Highest version this renderer can speak.
        max_version: u16,
    },
    /// Confirms OS sandbox activation before any untrusted content is accepted.
    RendererReady {
        /// Process id echoed from `InitRenderer`.
        process_id: ProcessId,
        /// Whether the OS sandbox is verifiably active.
        sandbox_enforced: bool,
    },
    /// Confirms the renderer locked itself to the assigned site.
    SiteAssigned {
        /// Site the process is locked to.
        site: SiteKey,
    },
    /// A document finished parsing, scripting and its first frame.
    DocLoaded {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// DOM mutations the page's own scripts performed, counted in-process.
        dom_mutations: u32,
        /// Script failures recorded while loading.
        script_errors: u16,
        /// Elapsed microseconds for load-through-first-frame.
        elapsed_us: u64,
    },
    /// Header of a produced frame; `chunks` chunk messages follow.
    FrameHeader {
        /// View generation.
        view: ViewId,
        /// Navigation the frame answers.
        nav: NavId,
        /// Frame sequence within `(view, nav)`.
        frame: FrameSeq,
        /// Device pixel width.
        width: u32,
        /// Device pixel height.
        height: u32,
        /// Row stride in bytes.
        stride: u32,
        /// Pixel layout.
        format: PixelFormat,
        /// Total pixel payload across all chunks.
        total_bytes: u32,
        /// Number of `FrameChunk` messages that follow.
        chunks: u16,
        /// Reported damage.
        damage: DamageRect,
        /// Where the pixels came from: 1 = fresh layout+paint, 2 = re-paint only.
        paint_kind: u8,
    },
    /// One chunk of a produced frame.
    FrameChunk {
        /// View generation.
        view: ViewId,
        /// Frame sequence this chunk belongs to.
        frame: FrameSeq,
        /// Zero-based chunk index.
        index: u16,
        /// Chunk payload, at most `MAX_CHUNK_BYTES`.
        bytes: Vec<u8>,
    },
    /// A tick finished.
    TickDone {
        /// View generation.
        view: ViewId,
        /// Navigation the tick answers.
        nav: NavId,
        /// Task id.
        task: TaskId,
        /// Request being answered.
        request: u64,
        /// DOM mutations the tick's callbacks performed.
        dom_mutations: u32,
        /// Whether a frame follows.
        painted: bool,
        /// Whether any JavaScript timer or animation-frame callback ran.
        callbacks_ran: bool,
        /// Whether DOM-tracked transitions or pending animation events remain.
        active_dom_animations: bool,
    },
    /// A task acknowledged cancellation.
    Cancelled {
        /// Cancelled task.
        task: TaskId,
        /// Request being settled, zero when it was a bare cancel.
        request: u64,
    },
    /// A command failed.
    Error {
        /// Stable failure code.
        code: ErrorCode,
        /// Redaction-safe detail, short.
        detail: String,
        /// Request being settled, zero when not tied to one.
        request: u64,
    },
    /// Liveness response matching a kernel `Ping`.
    Pong {
        /// Echoed nonce.
        nonce: u64,
    },
    /// Confirms orderly shutdown at the requested reason.
    ShuttingDown {
        /// Reason echoed from `Shutdown`.
        reason: ShutdownReason,
    },
    /// An `Eval` finished.
    EvalDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Echoed task id.
        task: TaskId,
        /// Request being answered.
        request: u64,
        /// DOM mutations the evaluation performed.
        dom_mutations: u32,
        /// Whether a frame follows.
        painted: bool,
        /// The expression's string value.
        value: String,
    },
    /// An `Accessibility` scan finished.
    AccessibilityDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Flattened accessible nodes in preorder.
        nodes: Vec<A11yNode>,
    },
    /// A `HitTest` finished.
    HitTestDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Whether anything was hit.
        found: bool,
        /// Element tag name, empty when `found` is false.
        tag: String,
        /// Element `id`, when it has one.
        dom_id: String,
        /// Child-owned element handle, zero when no element was resolved.
        handle: u64,
        /// Element `href`, when it has one.
        href: String,
        /// Border box left, in CSS pixels.
        x: f32,
        /// Border box top, in CSS pixels.
        y: f32,
        /// Border box width, in CSS pixels.
        width: f32,
        /// Border box height, in CSS pixels.
        height: f32,
    },
    /// A `Focusables` scan finished.
    FocusablesDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Focus stops in tab order, each with its child element handle.
        stops: Vec<FocusStop>,
    },
    /// A `VisibleText` scan finished.
    VisibleTextDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Rendered text.
        text: String,
    },
    /// The ring exists; the kernel may open `name` for `bytes`.
    RingAttached {
        /// View generation.
        view: ViewId,
        /// POSIX shm name, including the leading slash.
        name: String,
        /// Pixel slot size.
        bytes: u32,
    },
    /// Ring creation failed; the chunk path stays in force for this view.
    RingFailed {
        /// View generation.
        view: ViewId,
        /// Short reason.
        detail: String,
    },
    /// A frame is in the ring: header plus damage, no pixel bytes on the socket.
    FrameReady {
        /// View generation.
        view: ViewId,
        /// Navigation the frame answers.
        nav: NavId,
        /// Frame sequence.
        frame: FrameSeq,
        /// Bytes the renderer copied into the slot.
        copied: u32,
        /// Damaged rectangles.
        damage: Vec<(u32, u32, u32, u32)>,
    },
    /// A pointer, key or IME message was handled.
    InputDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Whether observable document state changed.
        changed: bool,
        /// Whether a frame follows.
        painted: bool,
        /// Whether the event's default action may proceed.
        allowed: bool,
        /// Whether the hovered element changed.
        hover_changed: bool,
    },
    /// A typed document operation finished.
    DomDone {
        /// View generation.
        view: ViewId,
        /// Navigation.
        nav: NavId,
        /// Request being answered.
        request: u64,
        /// Operation result.
        result: DomResult,
    },
    /// Opens the stream carrying one encoded answer longer than
    /// [`MAX_INLINE_ANSWER_BYTES`].
    BulkBegin {
        /// Request the streamed answer names.
        request: u64,
        /// Exact byte length of the encoded answer.
        bytes: u32,
    },
    /// The next bytes of the open stream, in order.
    BulkChunk {
        /// Request the streamed answer names.
        request: u64,
        /// Between 1 and [`MAX_CHUNK_BYTES`] bytes.
        bytes: Vec<u8>,
    },
}

impl RendererToKernel {
    /// The request this message answers for good, if it is an answer.
    #[must_use]
    pub const fn answered_request(&self) -> Option<u64> {
        match self {
            Self::DocLoaded { request, .. }
            | Self::TickDone { request, .. }
            | Self::Cancelled { request, .. }
            | Self::Error { request, .. }
            | Self::EvalDone { request, .. }
            | Self::HitTestDone { request, .. }
            | Self::FocusablesDone { request, .. }
            | Self::VisibleTextDone { request, .. }
            | Self::InputDone { request, .. }
            | Self::AccessibilityDone { request, .. }
            | Self::DomDone { request, .. } => Some(*request),
            _ => None,
        }
    }
}

/// Total error taxonomy for wire encoding and decoding.
///
/// Wire inputs are canonical byte-for-byte serializations: a decoded message must re-encode to
/// exactly the accepted input. Normalizable domain text such as uppercase site schemes/hosts is
/// therefore rejected at the decoder boundary rather than silently rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Frame exceeded `MAX_MESSAGE_BYTES`, or a message `MAX_BULK_BYTES`.
    FrameTooLarge,
    /// String field exceeded its declared maximum.
    StringTooLong,
    /// Blob field exceeded its declared maximum.
    BlobTooLong,
    /// Input ended before all required fields were read.
    UnexpectedEof,
    /// Header protocol version did not match `PROTOCOL_VERSION`.
    UnsupportedVersion(u16),
    /// Discriminant tag is not defined in the schema.
    UnknownTag(u8),
    /// Enum byte is not a defined variant.
    UnknownVariant(u8),
    /// String bytes were not valid UTF-8.
    InvalidUtf8,
    /// Decoded domain value failed invariant validation (for example zero capability or bad site).
    InvalidDomainValue,
    /// Unconsumed trailing bytes remained after decoding a message.
    TrailingBytes,
    /// The version range named is empty or inverted.
    EmptyVersionRange,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge => f.write_str("IPC frame or message exceeds its maximum length"),
            Self::StringTooLong => f.write_str("IPC string exceeds its maximum length"),
            Self::BlobTooLong => f.write_str("IPC blob exceeds its maximum length"),
            Self::UnexpectedEof => f.write_str("unexpected end of IPC frame"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported IPC protocol version {v}"),
            Self::UnknownTag(tag) => write!(f, "unknown IPC message tag {tag}"),
            Self::UnknownVariant(byte) => write!(f, "unknown IPC enum variant {byte}"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 in IPC string"),
            Self::InvalidDomainValue => f.write_str("IPC field failed domain validation"),
            Self::TrailingBytes => f.write_str("unexpected trailing bytes in IPC frame"),
            Self::EmptyVersionRange => f.write_str("empty or inverted IPC version range"),
        }
    }
}

impl std::error::Error for WireError {}

/// Negotiates one version out of an overlap, or reports that none exists.
///
/// Both ranges are inclusive. `local` is the caller's own range, `peer` the
/// advertised one, and `prefer` the value to pick when several overlap (the
/// caller's maximum is the usual choice).
///
/// # Errors
/// Returns [`WireError::EmptyVersionRange`] for an inverted range or no overlap.
pub fn negotiate_version(
    local: (u16, u16),
    peer: (u16, u16),
    prefer: u16,
) -> Result<u16, WireError> {
    if local.0 > local.1 || peer.0 > peer.1 {
        return Err(WireError::EmptyVersionRange);
    }
    let low = local.0.max(peer.0);
    let high = local.1.min(peer.1);
    if low > high {
        return Err(WireError::EmptyVersionRange);
    }
    Ok(prefer.clamp(low, high))
}

/// Encodes a [`KernelToRenderer`] message into a bounded binary payload.
///
/// Delegates to the `.aeidl`-generated `generated::legacy_v5` codec.
///
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds or a version range is empty.
pub fn encode_kernel_message(msg: &KernelToRenderer) -> Result<Vec<u8>, WireError> {
    legacy_bridge::encode_kernel_v5(msg)
}

/// Decodes a [`KernelToRenderer`] message with total bounds and invariant validation.
///
/// Delegates to the `.aeidl`-generated `generated::legacy_v5` codec.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
pub fn decode_kernel_message(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    legacy_bridge::decode_kernel_v5(bytes)
}

/// Encodes a [`RendererToKernel`] message into a bounded binary payload.
///
/// Delegates to the `.aeidl`-generated `generated::legacy_v5` codec.
///
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds or a version range is empty.
pub fn encode_renderer_message(msg: &RendererToKernel) -> Result<Vec<u8>, WireError> {
    legacy_bridge::encode_renderer_v5(msg)
}

/// Decodes a [`RendererToKernel`] message with total bounds and invariant validation.
///
/// Delegates to the `.aeidl`-generated `generated::legacy_v5` codec.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
pub fn decode_renderer_message(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    legacy_bridge::decode_renderer_v5(bytes)
}

/// Encodes a [`KernelToRenderer`] message at the given wire version.
///
/// # Errors
/// Returns [`WireError`] for an unsupported version or unbounded field.
pub fn encode_kernel_message_at(
    version: u16,
    msg: &KernelToRenderer,
) -> Result<Vec<u8>, WireError> {
    if version != PROTOCOL_LEGACY_VERSION {
        return encode_kernel_message(msg);
    }
    legacy_bridge::encode_kernel_v1(msg)
}

/// Decodes a v1 [`KernelToRenderer`] message.
///
/// # Errors
/// Returns [`WireError`] on any malformed or non-v1 input.
pub fn decode_kernel_message_v1(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    legacy_bridge::decode_kernel_v1(bytes)
}

/// Decodes either a v1 message or a current one, choosing by header version.
///
/// # Errors
/// Returns [`WireError::UnsupportedVersion`] for a version this revision does not speak.
pub fn decode_kernel_message_any(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    match header_version(bytes)? {
        PROTOCOL_LEGACY_VERSION => decode_kernel_message_v1(bytes),
        PROTOCOL_MIN_VERSION..=PROTOCOL_MAX_VERSION => decode_kernel_message(bytes),
        other => Err(WireError::UnsupportedVersion(other)),
    }
}

/// Encodes a [`RendererToKernel`] message at the given wire version.
///
/// # Errors
/// Returns [`WireError`] for an unsupported version or unbounded field.
pub fn encode_renderer_message_at(
    version: u16,
    msg: &RendererToKernel,
) -> Result<Vec<u8>, WireError> {
    if version != PROTOCOL_LEGACY_VERSION {
        return encode_renderer_message(msg);
    }
    legacy_bridge::encode_renderer_v1(msg)
}

/// Decodes a v1 [`RendererToKernel`] message.
///
/// # Errors
/// Returns [`WireError`] on any malformed or non-v1 input.
pub fn decode_renderer_message_v1(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    legacy_bridge::decode_renderer_v1(bytes)
}

/// Decodes either a v1 or a current renderer message by header version.
///
/// # Errors
/// Returns [`WireError::UnsupportedVersion`] for an unknown version.
pub fn decode_renderer_message_any(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    match header_version(bytes)? {
        PROTOCOL_LEGACY_VERSION => decode_renderer_message_v1(bytes),
        PROTOCOL_MIN_VERSION..=PROTOCOL_MAX_VERSION => decode_renderer_message(bytes),
        other => Err(WireError::UnsupportedVersion(other)),
    }
}

fn header_version(bytes: &[u8]) -> Result<u16, WireError> {
    match (bytes.first(), bytes.get(1)) {
        (Some(low), Some(high)) => Ok(u16::from_le_bytes([*low, *high])),
        _ => Err(WireError::UnexpectedEof),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> Result<CapabilityToken, WireError> {
        CapabilityToken::new(0xDEAD_BEEF_CAFE_BABE).ok_or(WireError::InvalidDomainValue)
    }

    fn view() -> Result<ViewId, WireError> {
        ViewId::new(9).ok_or(WireError::InvalidDomainValue)
    }

    fn task() -> Result<TaskId, WireError> {
        TaskId::new(5).ok_or(WireError::InvalidDomainValue)
    }

    fn frame() -> Result<FrameSeq, WireError> {
        FrameSeq::new(1).ok_or(WireError::InvalidDomainValue)
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn kernel_messages_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let samples = [
            KernelToRenderer::Hello {
                min_version: 2,
                max_version: 4,
            },
            KernelToRenderer::InitRenderer {
                process_id: ProcessId::new(7),
                protocol_version: PROTOCOL_VERSION,
            },
            KernelToRenderer::AssignSite {
                partition_id: StoragePartitionId::new(3),
                site: SiteKey::new("https", "example.org")?,
                capability_token: token()?,
            },
            KernelToRenderer::CreateView {
                view: view()?,
                width: 800,
                height: 600,
                scale_milli: 2000,
            },
            KernelToRenderer::LoadDocument {
                view: view()?,
                nav: NavId::new(2),
                task: task()?,
                request: 7,
                url: "https://example.org/".to_owned(),
                html: "<!doctype html><p>hi".to_owned(),
                scroll_x: -4,
                scroll_y: 12,
                first_frame: 3,
            },
            KernelToRenderer::Tick {
                view: view()?,
                nav: NavId::new(3),
                task: task()?,
                request: 7,
                now_ms: 99,
                advance_clock_only: false,
            },
            KernelToRenderer::Scroll {
                view: view()?,
                request: 7,
                x: 1,
                y: 2,
            },
            KernelToRenderer::Resize {
                view: view()?,
                width: 1,
                height: 2,
                scale_milli: 1000,
            },
            KernelToRenderer::Cancel { task: task()? },
            KernelToRenderer::Ping { nonce: 99 },
            KernelToRenderer::Shutdown {
                reason: ShutdownReason::Restart,
            },
            KernelToRenderer::Eval {
                view: view()?,
                nav: NavId::new(3),
                task: task()?,
                request: 7,
                expr: "document.title".to_owned(),
            },
            KernelToRenderer::HitTest {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                x: 12.5,
                y: -3.25,
            },
            KernelToRenderer::Focusables {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
            },
            KernelToRenderer::VisibleText {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
            },
            KernelToRenderer::Pointer {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                pointer: PointerKind::Wheel,
                x: 1.0,
                y: 2.0,
                dx: 0.0,
                dy: -40.0,
                button: 0,
                click_count: 1,
                modifiers: 8,
            },
            KernelToRenderer::Key {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                key: KeyKind::Down,
                name: "a".to_owned(),
                code: "KeyA".to_owned(),
                text: "a".to_owned(),
                modifiers: 0,
                repeat: false,
            },
            KernelToRenderer::Ime {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                ime: ImeKind::Commit,
                text: "日本".to_owned(),
            },
            KernelToRenderer::AttachRing {
                view: view()?,
                name: "/ae-ring-1".to_owned(),
                bytes: 4096,
            },
            KernelToRenderer::FrameRelease {
                view: view()?,
                frame: frame()?,
            },
            KernelToRenderer::DestroyView {
                view: view()?,
                keep_ring: true,
            },
            KernelToRenderer::Accessibility {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::State { now_ms: 500 },
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::Focus(FocusAction::SetVisible(true)),
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::Geometry(GeometryQuery::FragmentTarget("top".to_owned())),
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::Selection(SelectionOp::DragRange {
                    start_handle: 0x1_0000_0002,
                    end_handle: 0x1_0000_0004,
                }),
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::FindText {
                    query: "needle".to_owned(),
                },
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::Activate(ActivationTarget::FocusedForm),
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::ControlWrite {
                    handle: Some(0x1_0000_0002),
                    value: "typed".to_owned(),
                    reflect_attribute: true,
                },
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::Editable(EditableOp::InsertText("hello".to_owned())),
            },
            KernelToRenderer::Dom {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
                op: DomOp::TakeNavigation,
            },
            KernelToRenderer::AttachFonts { bytes: 4096 },
            KernelToRenderer::AttachLoader {
                view: view()?,
                policy: "script-src 'none'".to_owned(),
            },
            KernelToRenderer::LoadDocumentShm {
                view: view()?,
                nav: NavId::new(3),
                task: task()?,
                request: 8,
                url_bytes: 15,
                html_bytes: 512 * 1024,
                scroll_x: 0,
                scroll_y: 120,
                first_frame: 2,
            },
            KernelToRenderer::BulkCommand { bytes: 300_000 },
        ];

        for msg in samples {
            let encoded = encode_kernel_message(&msg)?;
            let decoded = decode_kernel_message(&encoded)?;
            assert_eq!(decoded, msg);
        }
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn renderer_messages_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let samples = vec![
            RendererToKernel::BulkBegin {
                request: 7,
                bytes: 300_000,
            },
            RendererToKernel::BulkChunk {
                request: 7,
                bytes: vec![9; MAX_CHUNK_BYTES],
            },
            RendererToKernel::HelloAck {
                accepted_version: 2,
            },
            RendererToKernel::Reject {
                min_version: 2,
                max_version: 2,
            },
            RendererToKernel::RendererReady {
                process_id: ProcessId::new(7),
                sandbox_enforced: true,
            },
            RendererToKernel::SiteAssigned {
                site: SiteKey::new("https", "example.org")?,
            },
            RendererToKernel::DocLoaded {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                dom_mutations: 3,
                script_errors: 0,
                elapsed_us: 400,
            },
            RendererToKernel::FrameHeader {
                view: view()?,
                nav: NavId::new(1),
                frame: frame()?,
                width: 4,
                height: 2,
                stride: 16,
                format: PixelFormat::Rgba8,
                total_bytes: 32,
                chunks: 1,
                damage: DamageRect::full(4, 2),
                paint_kind: 1,
            },
            RendererToKernel::FrameChunk {
                view: view()?,
                frame: frame()?,
                index: 0,
                bytes: vec![7; 32],
            },
            RendererToKernel::TickDone {
                view: view()?,
                nav: NavId::new(1),
                task: task()?,
                request: 7,
                dom_mutations: 0,
                painted: true,
                callbacks_ran: true,
                active_dom_animations: false,
            },
            RendererToKernel::Cancelled {
                task: task()?,
                request: 7,
            },
            RendererToKernel::Error {
                code: ErrorCode::UnknownView,
                request: 7,
                detail: "view 4".to_owned(),
            },
            RendererToKernel::Pong { nonce: 99 },
            RendererToKernel::ShuttingDown {
                reason: ShutdownReason::ParentExit,
            },
            RendererToKernel::EvalDone {
                view: view()?,
                nav: NavId::new(1),
                task: task()?,
                request: 7,
                dom_mutations: 2,
                painted: true,
                value: "Example".to_owned(),
            },
            RendererToKernel::HitTestDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                found: true,
                tag: "a".to_owned(),
                dom_id: "next".to_owned(),
                handle: 0x1_0000_0002,
                href: "https://example.org/".to_owned(),
                x: 1.0,
                y: 2.0,
                width: 30.0,
                height: 12.0,
            },
            RendererToKernel::FocusablesDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                stops: vec![
                    FocusStop {
                        id: 1,
                        handle: 0x1_0000_0002,
                        label: "a#next".to_owned(),
                    },
                    FocusStop {
                        id: 2,
                        handle: 0x1_0000_0005,
                        label: "input#q".to_owned(),
                    },
                ],
            },
            RendererToKernel::VisibleTextDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                text: "hello".to_owned(),
            },
            RendererToKernel::InputDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                changed: true,
                painted: false,
                allowed: true,
                hover_changed: false,
            },
            RendererToKernel::RingAttached {
                view: view()?,
                name: "/ae-ring-1".to_owned(),
                bytes: 4096,
            },
            RendererToKernel::RingFailed {
                view: view()?,
                detail: "denied".to_owned(),
            },
            RendererToKernel::FrameReady {
                view: view()?,
                nav: NavId::new(1),
                frame: frame()?,
                copied: 64,
                damage: vec![(0, 0, 4, 4)],
            },
            RendererToKernel::AccessibilityDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                nodes: vec![A11yNode {
                    id: 3,
                    role: "heading".to_owned(),
                    level: 1,
                    name: "Title".to_owned(),
                    description: "desc".to_owned(),
                    dom_id: "title".to_owned(),
                    handle: 0x1_0000_0003,
                    focused: true,
                    x: 1.0,
                    y: 2.0,
                    width: 30.0,
                    height: 12.0,
                }],
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::State(DocumentState {
                    scroll_x: 0,
                    scroll_y: 24,
                    focused_handle: Some(0x1_0000_0002),
                    focused_id: "q".to_owned(),
                    focused_tag: "input".to_owned(),
                    focused_input_type: "text".to_owned(),
                    focused_has_link: false,
                    focused_is_password: false,
                    focused_is_text_entry: true,
                    focused_is_editable: false,
                    has_selected_text: true,
                    selected_fragments: 0,
                    hovered_handle: None,
                    active_transitions: false,
                    pending_animation_events: false,
                    next_wake_deadline_ms: Some(100),
                    title: "Example".to_owned(),
                    history_index: 0,
                    history_length: 1,
                }),
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Selection(SelectionReport {
                    changed: true,
                    selected_text: "hello".to_owned(),
                    copied_text: "hello".to_owned(),
                    highlighted_fragments: 1,
                }),
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Find(vec![(0x1_0000_0002, 1, 4)]),
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Activation(ActivationResult::Form {
                    action: "https://example.org/submit".to_owned(),
                    method: 1,
                    encoding: 0,
                    body: Some(b"q=x".to_vec()),
                }),
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Geometry(GeometryReport {
                    found: true,
                    handle: 0x1_0000_0002,
                    x: 1.0,
                    y: 2.0,
                    width: 30.0,
                    height: 12.0,
                }),
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Focus {
                    focused: Some(0x1_0000_0002),
                    focused_id: "q".to_owned(),
                },
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Ack { changed: true },
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Text {
                    text: "edited".to_owned(),
                },
            },
            RendererToKernel::DomDone {
                view: view()?,
                nav: NavId::new(1),
                request: 7,
                result: DomResult::Navigation {
                    pending: Some(PendingNavigation {
                        url: "https://example.org/next".to_owned(),
                        replace: false,
                        reload: true,
                        history_delta: 0,
                    }),
                },
            },
        ];

        for msg in samples {
            let encoded = encode_renderer_message(&msg)?;
            let decoded = decode_renderer_message(&encoded)?;
            assert_eq!(decoded, msg);
        }
        Ok(())
    }

    #[test]
    fn rejects_malformed_frames() {
        let [low, high] = PROTOCOL_VERSION.to_le_bytes();
        assert_eq!(decode_kernel_message(&[]), Err(WireError::UnexpectedEof));
        assert_eq!(
            decode_kernel_message(&[99, 0, 11, 0]),
            Err(WireError::UnsupportedVersion(99))
        );
        // Current header with an unknown tag. A v1 header decodes only through
        // `decode_kernel_message_any`, which is the entry point peers use.
        assert_eq!(
            decode_kernel_message(&[low, high, 250]),
            Err(WireError::UnknownTag(250))
        );
        assert_eq!(
            decode_kernel_message_any(&[low, high, 250]),
            Err(WireError::UnknownTag(250))
        );
        assert_eq!(
            decode_kernel_message_any(&[7, 0, 4]),
            Err(WireError::UnsupportedVersion(7))
        );
        assert_eq!(
            decode_kernel_message(&[low, high, 11, 0, 0xFF]),
            Err(WireError::TrailingBytes)
        );
        // Non-boolean byte for sandbox_enforced.
        assert_eq!(
            decode_renderer_message(&[low, high, 3, 1, 0, 0, 0, 0, 0, 0, 0, 2]),
            Err(WireError::UnknownVariant(2))
        );
        // Zero view id.
        assert_eq!(
            decode_kernel_message(&[
                low, high, 4, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0
            ]),
            Err(WireError::InvalidDomainValue)
        );
        // An accessibility scan larger than the wire bound is refused before
        // any node is read.
        let mut oversized = vec![low, high, 21];
        oversized.extend_from_slice(&9_u64.to_le_bytes());
        oversized.extend_from_slice(&1_u64.to_le_bytes());
        oversized.extend_from_slice(&7_u64.to_le_bytes());
        oversized.extend_from_slice(
            &u32::try_from(MAX_A11Y_NODES + 1)
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        assert_eq!(
            decode_renderer_message(&oversized),
            Err(WireError::InvalidDomainValue)
        );
    }

    #[test]
    fn legacy_v1_messages_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let token = CapabilityToken::new(0xABCD_1234).ok_or(WireError::InvalidDomainValue)?;
        let samples = [
            KernelToRenderer::InitRenderer {
                process_id: ProcessId::new(4),
                protocol_version: PROTOCOL_LEGACY_VERSION,
            },
            KernelToRenderer::AssignSite {
                partition_id: StoragePartitionId::new(1),
                site: SiteKey::new("https", "example.org")?,
                capability_token: token,
            },
            KernelToRenderer::Shutdown {
                reason: ShutdownReason::Clean,
            },
        ];
        for msg in samples {
            let encoded = encode_kernel_message_at(PROTOCOL_LEGACY_VERSION, &msg)?;
            assert_eq!(
                decode_kernel_message_any(&encoded)?,
                match &msg {
                    KernelToRenderer::Shutdown { .. } => KernelToRenderer::Shutdown {
                        reason: ShutdownReason::Clean
                    },
                    other => other.clone(),
                }
            );
        }
        let ready = RendererToKernel::RendererReady {
            process_id: ProcessId::new(4),
            sandbox_enforced: true,
        };
        let encoded = encode_renderer_message_at(PROTOCOL_LEGACY_VERSION, &ready)?;
        assert_eq!(decode_renderer_message_any(&encoded)?, ready);
        // Frame messages do not exist at v1.
        assert!(
            encode_renderer_message_at(
                PROTOCOL_LEGACY_VERSION,
                &RendererToKernel::Pong { nonce: 1 }
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn handshake_tolerates_foreign_header_version() {
        // A v3 peer's Hello must still decode, so mismatch is reported as Reject
        // rather than as an undecodable frame.
        let mut hello = encode_kernel_message(&KernelToRenderer::Hello {
            min_version: 3,
            max_version: 3,
        });
        assert!(hello.is_ok());
        if let Ok(bytes) = hello.as_mut() {
            bytes[0] = 3;
        }
        assert_eq!(
            decode_kernel_message(&hello.unwrap_or_default()),
            Ok(KernelToRenderer::Hello {
                min_version: 3,
                max_version: 3
            })
        );
    }

    #[test]
    fn rejects_inverted_ranges_and_oversized_blobs() {
        assert_eq!(
            encode_kernel_message(&KernelToRenderer::Hello {
                min_version: 4,
                max_version: 3
            }),
            Err(WireError::EmptyVersionRange)
        );
        assert_eq!(
            encode_renderer_message(&RendererToKernel::Reject {
                min_version: 9,
                max_version: 1
            }),
            Err(WireError::EmptyVersionRange)
        );
        let too_big = "x".repeat(MAX_HTML_BYTES + 1);
        assert_eq!(
            encode_kernel_message(&KernelToRenderer::LoadDocument {
                view: ViewId::new(1).unwrap_or(ViewId(1)),
                nav: NavId::new(1),
                task: TaskId::new(1).unwrap_or(TaskId(1)),
                request: 1,
                url: "https://a.test/".to_owned(),
                html: too_big,
                scroll_x: 0,
                scroll_y: 0,
                first_frame: 1,
            }),
            Err(WireError::BlobTooLong)
        );
        assert_eq!(
            encode_kernel_message(&KernelToRenderer::AttachFonts {
                bytes: u32::try_from(MAX_FONT_SHM_BYTES + 1).unwrap_or(u32::MAX),
            }),
            Err(WireError::BlobTooLong)
        );
        assert_eq!(
            encode_kernel_message(&KernelToRenderer::LoadDocumentShm {
                view: ViewId::new(1).unwrap_or(ViewId(1)),
                nav: NavId::new(1),
                task: TaskId::new(1).unwrap_or(TaskId(1)),
                request: 1,
                url_bytes: 15,
                html_bytes: u32::try_from(MAX_BULK_BYTES + 1).unwrap_or(u32::MAX),
                scroll_x: 0,
                scroll_y: 0,
                first_frame: 1,
            }),
            Err(WireError::BlobTooLong)
        );
    }

    #[test]
    fn bulk_messages_are_bounded_and_always_make_progress() {
        let over = u32::try_from(MAX_BULK_BYTES + 1).unwrap_or(u32::MAX);
        for (bytes, error) in [
            (0, WireError::InvalidDomainValue),
            (over, WireError::BlobTooLong),
        ] {
            assert_eq!(
                encode_kernel_message(&KernelToRenderer::BulkCommand { bytes }),
                Err(error)
            );
            assert_eq!(
                encode_renderer_message(&RendererToKernel::BulkBegin { request: 1, bytes }),
                Err(error)
            );
        }
        for (len, error) in [
            (0, WireError::InvalidDomainValue),
            (MAX_CHUNK_BYTES + 1, WireError::BlobTooLong),
        ] {
            assert_eq!(
                encode_renderer_message(&RendererToKernel::BulkChunk {
                    request: 1,
                    bytes: vec![0; len],
                }),
                Err(error)
            );
        }
        // The same bounds hold for bytes a sender wrote by hand.
        let mut forged = encode_renderer_message(&RendererToKernel::BulkBegin {
            request: 1,
            bytes: 1,
        })
        .unwrap_or_default();
        let at = forged.len() - 4;
        forged[at..].copy_from_slice(&over.to_le_bytes());
        assert_eq!(
            decode_renderer_message(&forged),
            Err(WireError::BlobTooLong)
        );
    }

    #[test]
    fn negotiates_only_inside_the_overlap() {
        assert_eq!(negotiate_version((2, 2), (1, 9), 9), Ok(2));
        assert_eq!(negotiate_version((2, 5), (4, 9), 9), Ok(5));
        assert_eq!(negotiate_version((2, 5), (4, 9), 3), Ok(4));
        assert_eq!(
            negotiate_version((2, 2), (3, 4), 4),
            Err(WireError::EmptyVersionRange)
        );
        assert_eq!(
            negotiate_version((5, 2), (1, 9), 4),
            Err(WireError::EmptyVersionRange)
        );
    }

    #[test]
    fn rejects_noncanonical_site_wire_text() -> Result<(), Box<dyn std::error::Error>> {
        let canonical = SiteKey::new("https", "example.org")?;
        let msg = RendererToKernel::SiteAssigned { site: canonical };
        let mut encoded = encode_renderer_message(&msg)?;
        // Uppercase the leading host byte in the canonical frame. The domain type normalizes it,
        // but the wire contract requires byte-exact canonical input.
        let host_offset = 3 + 8 + 4 + 5 + 4;
        if let Some(byte) = encoded.get_mut(host_offset) {
            *byte = b'E';
        }
        assert_eq!(
            decode_renderer_message(&encoded),
            Err(WireError::InvalidDomainValue)
        );
        Ok(())
    }
}
