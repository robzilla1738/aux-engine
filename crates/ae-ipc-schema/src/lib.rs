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
//! # Bounds
//!
//! Control frames are capped at [`MAX_MESSAGE_BYTES`]; strings, document
//! payloads and frame chunks have their own caps. A frame's pixels travel as a
//! [`RendererToKernel::FrameHeader`] followed by exactly `chunks`
//! [`RendererToKernel::FrameChunk`] messages, each below [`MAX_CHUNK_BYTES`], so
//! a receiver can reassemble without trusting the sender's byte counts.

use std::fmt;

use ae_base::{CapabilityToken, ProcessId, SiteKey, StoragePartitionId};

/// Legacy protocol version accepted from peers that predate negotiation.
///
/// A v1 peer opens with `InitRenderer` and never sends `Hello`, so the version is
/// inferred from the first message instead of negotiated. v1 carries only the
/// lifecycle messages (no views, documents or frames).
pub const PROTOCOL_LEGACY_VERSION: u16 = 1;

/// Lowest protocol version this revision can speak.
pub const PROTOCOL_MIN_VERSION: u16 = 4;

/// Highest protocol version this revision can speak.
pub const PROTOCOL_MAX_VERSION: u16 = 4;

/// Version written into every outbound frame header.
pub const PROTOCOL_VERSION: u16 = PROTOCOL_MAX_VERSION;

/// Process exit code used when no protocol version is shared.
///
/// Distinct from a plain `1` failure so a supervisor can classify the exit
/// without parsing stderr.
pub const PROTOCOL_MISMATCH_EXIT: u8 = 3;

/// Maximum serialized message frame length accepted over control channels (1 MiB).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Maximum UTF-8 byte length of a single short string field (site, URL).
pub const MAX_STRING_BYTES: usize = 4096;

/// Maximum document markup carried by one `LoadDocument` message (256 KiB).
pub const MAX_HTML_BYTES: usize = 256 * 1024;

/// Maximum source or result text carried by an eval or text message (64 KiB).
pub const MAX_EXPR_BYTES: usize = 64 * 1024;

/// Maximum focus stops one scan may report.
pub const MAX_FOCUS_STOPS: usize = 512;

/// Maximum accessibility nodes one scan may report.
pub const MAX_A11Y_NODES: usize = 1024;

/// Maximum UTF-8 bytes carried per accessibility name or description.
pub const MAX_A11Y_TEXT_BYTES: usize = 256;

/// Maximum damage rectangles one ringed frame may report.
pub const MAX_RING_DAMAGE: usize = 8;

/// Maximum payload of one `FrameChunk` (64 KiB).
pub const MAX_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum reassembled pixel payload for one frame (16 MiB, a 2048x2048 RGBA frame).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Queue bound for kernel commands parked in a renderer while a task runs.
///
/// A renderer that already holds this many undelivered commands answers
/// `Error { code: QueueFull }` for the next one instead of growing.
pub const MAX_PENDING_COMMANDS: usize = 64;

/// View generations a renderer can hold at once.
pub const MAX_LIVE_VIEWS: usize = 16;

const HEADER_BYTES: usize = 3; // u16 version + u8 tag

/// Handshake tags are decoded without comparing the header version.
const KERNEL_HANDSHAKE_TAGS: [u8; 1] = [1];
const RENDERER_HANDSHAKE_TAGS: [u8; 2] = [1, 2];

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

impl ShutdownReason {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Clean => 0,
            Self::Restart => 1,
            Self::ParentExit => 2,
            Self::ProtocolViolation => 3,
        }
    }
}

/// Stable renderer-side failure codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// A message arrived in a state that forbids it.
    UnexpectedMessage,
    /// `view` is not live in this renderer.
    UnknownView,
    /// All [`MAX_LIVE_VIEWS`] generations are in use.
    TooManyViews,
    /// `FrameHeader.chunks` exceeds what [`MAX_FRAME_BYTES`] allows.
    TooManyChunks,
    /// A chunk index or frame sequence arrived out of order.
    SequenceMismatch,
    /// Layout, paint or raster rejected the document.
    RenderFailed,
    /// The document payload exceeded [`MAX_HTML_BYTES`].
    PayloadTooLarge,
    /// The task was cancelled before it finished.
    Cancelled,
    /// A command could not be parked in the bounded queue.
    QueueFull,
    /// The command names a generation or navigation the view has left.
    StaleGeneration,
}

impl ErrorCode {
    const fn as_byte(self) -> u8 {
        match self {
            Self::UnexpectedMessage => 0,
            Self::UnknownView => 1,
            Self::TooManyViews => 2,
            Self::TooManyChunks => 3,
            Self::SequenceMismatch => 4,
            Self::RenderFailed => 5,
            Self::PayloadTooLarge => 6,
            Self::Cancelled => 7,
            Self::QueueFull => 8,
            Self::StaleGeneration => 9,
        }
    }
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

impl PointerKind {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Down => 0,
            Self::Up => 1,
            Self::Move => 2,
            Self::Wheel => 3,
        }
    }
}

/// Key transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// Key pressed.
    Down,
    /// Key released.
    Up,
}

impl KeyKind {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Down => 0,
            Self::Up => 1,
        }
    }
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

impl ImeKind {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Preedit => 0,
            Self::Commit => 1,
            Self::Cancel => 2,
        }
    }
}

/// Pixel layout of a produced frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// sRGB-encoded, straight-alpha RGBA8888, rows top-down.
    Rgba8,
}

impl PixelFormat {
    const fn as_byte(self) -> u8 {
        match self {
            Self::Rgba8 => 0,
        }
    }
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
        /// Cancellable task id.
        task: TaskId,
        /// Host monotonic clock, milliseconds.
        now_ms: u64,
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
        /// Task id.
        task: TaskId,
        /// DOM mutations the tick's callbacks performed.
        dom_mutations: u32,
        /// Whether a frame follows.
        painted: bool,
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
        /// Focus stops in tree order: opaque local id plus element description.
        stops: Vec<(u32, String)>,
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
    },
}

/// Total error taxonomy for wire encoding and decoding.
///
/// Wire inputs are canonical byte-for-byte serializations: a decoded message must re-encode to
/// exactly the accepted input. Normalizable domain text such as uppercase site schemes/hosts is
/// therefore rejected at the decoder boundary rather than silently rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Frame exceeded `MAX_MESSAGE_BYTES`.
    FrameTooLarge,
    /// String field exceeded `MAX_STRING_BYTES` or `u16::MAX`.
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
            Self::FrameTooLarge => f.write_str("IPC frame exceeds MAX_MESSAGE_BYTES"),
            Self::StringTooLong => f.write_str("IPC string exceeds MAX_STRING_BYTES"),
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
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds or a version range is empty.
#[allow(clippy::too_many_lines)]
pub fn encode_kernel_message(msg: &KernelToRenderer) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());

    match msg {
        KernelToRenderer::Hello {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            out.push(1);
            out.extend_from_slice(&min_version.to_le_bytes());
            out.extend_from_slice(&max_version.to_le_bytes());
        }
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } => {
            out.push(2);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.extend_from_slice(&protocol_version.to_le_bytes());
        }
        KernelToRenderer::AssignSite {
            partition_id,
            site,
            capability_token,
        } => {
            out.push(3);
            out.extend_from_slice(&partition_id.raw().to_le_bytes());
            write_str(&mut out, site.scheme())?;
            write_str(&mut out, site.host())?;
            out.extend_from_slice(&capability_token.raw().to_le_bytes());
        }
        KernelToRenderer::CreateView {
            view,
            width,
            height,
            scale_milli,
        } => {
            out.push(4);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&scale_milli.to_le_bytes());
        }
        KernelToRenderer::DestroyView { view } => {
            out.push(21);
            out.extend_from_slice(&view.raw().to_le_bytes());
        }
        KernelToRenderer::LoadDocument {
            view,
            nav,
            task,
            request,
            url,
            html,
            scroll_x,
            scroll_y,
            first_frame,
        } => {
            out.push(5);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            write_str(&mut out, url)?;
            write_blob(&mut out, html.as_bytes(), MAX_HTML_BYTES)?;
            out.extend_from_slice(&scroll_x.to_le_bytes());
            out.extend_from_slice(&scroll_y.to_le_bytes());
            out.extend_from_slice(&first_frame.to_le_bytes());
        }
        KernelToRenderer::Tick { view, task, now_ms } => {
            out.push(6);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&now_ms.to_le_bytes());
        }
        KernelToRenderer::Scroll {
            view,
            request,
            x,
            y,
        } => {
            out.push(7);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        KernelToRenderer::Resize {
            view,
            width,
            height,
            scale_milli,
        } => {
            out.push(8);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&scale_milli.to_le_bytes());
        }
        KernelToRenderer::Cancel { task } => {
            out.push(9);
            out.extend_from_slice(&task.raw().to_le_bytes());
        }
        KernelToRenderer::Ping { nonce } => {
            out.push(10);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        KernelToRenderer::Shutdown { reason } => {
            out.push(11);
            out.push(reason.as_byte());
        }
        KernelToRenderer::Eval {
            view,
            nav,
            task,
            request,
            expr,
        } => {
            out.push(12);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            write_blob(&mut out, expr.as_bytes(), MAX_EXPR_BYTES)?;
        }
        KernelToRenderer::HitTest {
            view,
            nav,
            request,
            x,
            y,
        } => {
            out.push(13);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            write_f32(&mut out, *x);
            write_f32(&mut out, *y);
        }
        KernelToRenderer::Focusables { view, nav, request }
        | KernelToRenderer::VisibleText { view, nav, request } => {
            out.push(if matches!(msg, KernelToRenderer::Focusables { .. }) {
                14
            } else {
                15
            });
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
        }
        KernelToRenderer::Pointer {
            view,
            nav,
            request,
            pointer,
            x,
            y,
            dx,
            dy,
            button,
            click_count,
            modifiers,
        } => {
            out.push(16);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.push(pointer.as_byte());
            write_f32(&mut out, *x);
            write_f32(&mut out, *y);
            write_f32(&mut out, *dx);
            write_f32(&mut out, *dy);
            out.push(*button);
            out.push(*click_count);
            out.push(*modifiers);
        }
        KernelToRenderer::Key {
            view,
            nav,
            request,
            key,
            name,
            code,
            text,
            modifiers,
            repeat,
        } => {
            out.push(17);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.push(key.as_byte());
            write_str(&mut out, name)?;
            write_str(&mut out, code)?;
            write_str(&mut out, text)?;
            out.push(*modifiers);
            out.push(u8::from(*repeat));
        }
        KernelToRenderer::AttachRing { view, name, bytes } => {
            out.push(19);
            out.extend_from_slice(&view.raw().to_le_bytes());
            write_str(&mut out, name)?;
            out.extend_from_slice(&bytes.to_le_bytes());
        }
        KernelToRenderer::FrameRelease { view, frame } => {
            out.push(20);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&frame.raw().to_le_bytes());
        }
        KernelToRenderer::Ime {
            view,
            nav,
            request,
            ime,
            text,
        } => {
            out.push(18);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.push(ime.as_byte());
            write_str(&mut out, text)?;
        }
        KernelToRenderer::Accessibility { view, nav, request } => {
            out.push(22);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
        }
    }

    if out.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    Ok(out)
}

/// Decodes a [`KernelToRenderer`] message with total bounds and invariant validation.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
#[allow(clippy::too_many_lines)]
pub fn decode_kernel_message(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    let (tag, mut reader) = Reader::begin(bytes, &KERNEL_HANDSHAKE_TAGS)?;
    let msg = match tag {
        1 => KernelToRenderer::Hello {
            min_version: reader.read_u16()?,
            max_version: reader.read_u16()?,
        },
        2 => KernelToRenderer::InitRenderer {
            process_id: ProcessId::new(reader.read_u64()?),
            protocol_version: reader.read_u16()?,
        },
        3 => {
            let partition_id = StoragePartitionId::new(reader.read_u64()?);
            let scheme = reader.read_str()?;
            let host = reader.read_str()?;
            let site = decode_canonical_site(scheme, host)?;
            let capability_token =
                CapabilityToken::new(reader.read_u64()?).ok_or(WireError::InvalidDomainValue)?;
            KernelToRenderer::AssignSite {
                partition_id,
                site,
                capability_token,
            }
        }
        4 => KernelToRenderer::CreateView {
            view: decode_view(reader.read_u64()?)?,
            width: reader.read_u32()?,
            height: reader.read_u32()?,
            scale_milli: reader.read_u32()?,
        },
        5 => KernelToRenderer::LoadDocument {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            task: decode_task(reader.read_u64()?)?,
            request: decode_request(reader.read_u64()?)?,
            url: reader.read_str()?.to_owned(),
            html: reader.read_blob_str(MAX_HTML_BYTES)?.to_owned(),
            scroll_x: reader.read_i32()?,
            scroll_y: reader.read_i32()?,
            first_frame: reader.read_u64()?,
        },
        6 => KernelToRenderer::Tick {
            view: decode_view(reader.read_u64()?)?,
            task: decode_task(reader.read_u64()?)?,
            now_ms: reader.read_u64()?,
        },
        7 => KernelToRenderer::Scroll {
            view: decode_view(reader.read_u64()?)?,
            request: decode_request(reader.read_u64()?)?,
            x: reader.read_i32()?,
            y: reader.read_i32()?,
        },
        8 => KernelToRenderer::Resize {
            view: decode_view(reader.read_u64()?)?,
            width: reader.read_u32()?,
            height: reader.read_u32()?,
            scale_milli: reader.read_u32()?,
        },
        9 => KernelToRenderer::Cancel {
            task: decode_task(reader.read_u64()?)?,
        },
        10 => KernelToRenderer::Ping {
            nonce: reader.read_u64()?,
        },
        11 => KernelToRenderer::Shutdown {
            reason: decode_shutdown_reason(reader.read_u8()?)?,
        },
        12 => KernelToRenderer::Eval {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            task: decode_task(reader.read_u64()?)?,
            request: decode_request(reader.read_u64()?)?,
            expr: reader.read_blob_str(MAX_EXPR_BYTES)?.to_owned(),
        },
        13 => KernelToRenderer::HitTest {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            x: reader.read_f32()?,
            y: reader.read_f32()?,
        },
        14 => KernelToRenderer::Focusables {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
        },
        15 => KernelToRenderer::VisibleText {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
        },
        16 => KernelToRenderer::Pointer {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            pointer: decode_pointer_kind(reader.read_u8()?)?,
            x: reader.read_f32()?,
            y: reader.read_f32()?,
            dx: reader.read_f32()?,
            dy: reader.read_f32()?,
            button: reader.read_u8()?,
            click_count: reader.read_u8()?,
            modifiers: reader.read_u8()?,
        },
        17 => KernelToRenderer::Key {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            key: decode_key_kind(reader.read_u8()?)?,
            name: reader.read_str()?.to_owned(),
            code: reader.read_str()?.to_owned(),
            text: reader.read_str()?.to_owned(),
            modifiers: reader.read_u8()?,
            repeat: reader.read_bool()?,
        },
        19 => KernelToRenderer::AttachRing {
            view: decode_view(reader.read_u64()?)?,
            name: reader.read_str()?.to_owned(),
            bytes: reader.read_u32()?,
        },
        21 => KernelToRenderer::DestroyView {
            view: decode_view(reader.read_u64()?)?,
        },
        20 => KernelToRenderer::FrameRelease {
            view: decode_view(reader.read_u64()?)?,
            frame: decode_frame_seq(reader.read_u64()?)?,
        },
        18 => KernelToRenderer::Ime {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            ime: decode_ime_kind(reader.read_u8()?)?,
            text: reader.read_str()?.to_owned(),
        },
        22 => KernelToRenderer::Accessibility {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
        },
        other => return Err(WireError::UnknownTag(other)),
    };
    // `LoadDocument` stores owned strings, so the borrow ends here regardless.
    reader.finish()?;
    match msg {
        KernelToRenderer::Hello {
            min_version,
            max_version,
        } if min_version > max_version => Err(WireError::EmptyVersionRange),
        _ => Ok(msg),
    }
}

/// Encodes a [`RendererToKernel`] message into a bounded binary payload.
///
/// # Errors
/// Returns [`WireError`] if any field exceeds wire bounds or a version range is empty.
#[allow(clippy::too_many_lines)]
pub fn encode_renderer_message(msg: &RendererToKernel) -> Result<Vec<u8>, WireError> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());

    match msg {
        RendererToKernel::HelloAck { accepted_version } => {
            out.push(1);
            out.extend_from_slice(&accepted_version.to_le_bytes());
        }
        RendererToKernel::Reject {
            min_version,
            max_version,
        } => {
            if min_version > max_version {
                return Err(WireError::EmptyVersionRange);
            }
            out.push(2);
            out.extend_from_slice(&min_version.to_le_bytes());
            out.extend_from_slice(&max_version.to_le_bytes());
        }
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => {
            out.push(3);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.push(u8::from(*sandbox_enforced));
        }
        RendererToKernel::SiteAssigned { site } => {
            out.push(4);
            write_str(&mut out, site.scheme())?;
            write_str(&mut out, site.host())?;
        }
        RendererToKernel::DocLoaded {
            view,
            nav,
            request,
            dom_mutations,
            script_errors,
            elapsed_us,
        } => {
            out.push(5);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.extend_from_slice(&dom_mutations.to_le_bytes());
            out.extend_from_slice(&script_errors.to_le_bytes());
            out.extend_from_slice(&elapsed_us.to_le_bytes());
        }
        RendererToKernel::FrameHeader {
            view,
            nav,
            frame,
            width,
            height,
            stride,
            format,
            total_bytes,
            chunks,
            damage,
            paint_kind,
        } => {
            out.push(6);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&frame.raw().to_le_bytes());
            out.extend_from_slice(&width.to_le_bytes());
            out.extend_from_slice(&height.to_le_bytes());
            out.extend_from_slice(&stride.to_le_bytes());
            out.push(format.as_byte());
            out.extend_from_slice(&total_bytes.to_le_bytes());
            out.extend_from_slice(&chunks.to_le_bytes());
            out.extend_from_slice(&damage.x.to_le_bytes());
            out.extend_from_slice(&damage.y.to_le_bytes());
            out.extend_from_slice(&damage.width.to_le_bytes());
            out.extend_from_slice(&damage.height.to_le_bytes());
            out.push(*paint_kind);
        }
        RendererToKernel::FrameChunk {
            view,
            frame,
            index,
            bytes,
        } => {
            out.push(7);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&frame.raw().to_le_bytes());
            out.extend_from_slice(&index.to_le_bytes());
            write_blob(&mut out, bytes, MAX_CHUNK_BYTES)?;
        }
        RendererToKernel::TickDone {
            view,
            task,
            dom_mutations,
            painted,
        } => {
            out.push(8);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&dom_mutations.to_le_bytes());
            out.push(u8::from(*painted));
        }
        RendererToKernel::Cancelled { task, request } => {
            out.push(9);
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
        }
        RendererToKernel::Error {
            code,
            detail,
            request,
        } => {
            out.push(10);
            out.push(code.as_byte());
            out.extend_from_slice(&request.to_le_bytes());
            write_str(&mut out, detail)?;
        }
        RendererToKernel::Pong { nonce } => {
            out.push(11);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        RendererToKernel::ShuttingDown { reason } => {
            out.push(12);
            out.push(reason.as_byte());
        }
        RendererToKernel::EvalDone {
            view,
            nav,
            task,
            request,
            dom_mutations,
            painted,
            value,
        } => {
            out.push(13);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&task.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.extend_from_slice(&dom_mutations.to_le_bytes());
            out.push(u8::from(*painted));
            write_blob(&mut out, value.as_bytes(), MAX_EXPR_BYTES)?;
        }
        RendererToKernel::HitTestDone {
            view,
            nav,
            request,
            found,
            tag,
            dom_id,
            href,
            x,
            y,
            width,
            height,
        } => {
            out.push(14);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.push(u8::from(*found));
            write_str(&mut out, tag)?;
            write_str(&mut out, dom_id)?;
            write_str(&mut out, href)?;
            write_f32(&mut out, *x);
            write_f32(&mut out, *y);
            write_f32(&mut out, *width);
            write_f32(&mut out, *height);
        }
        RendererToKernel::FocusablesDone {
            view,
            nav,
            request,
            stops,
        } => {
            out.push(15);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            let count = u16::try_from(stops.len()).map_err(|_| WireError::BlobTooLong)?;
            out.extend_from_slice(&count.to_le_bytes());
            for (local, description) in stops {
                out.extend_from_slice(&local.to_le_bytes());
                write_str(&mut out, description)?;
            }
        }
        RendererToKernel::VisibleTextDone {
            view,
            nav,
            request,
            text,
        } => {
            out.push(16);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            write_blob(&mut out, text.as_bytes(), MAX_EXPR_BYTES)?;
        }
        RendererToKernel::RingAttached { view, name, bytes } => {
            out.push(18);
            out.extend_from_slice(&view.raw().to_le_bytes());
            write_str(&mut out, name)?;
            out.extend_from_slice(&bytes.to_le_bytes());
        }
        RendererToKernel::RingFailed { view, detail } => {
            out.push(19);
            out.extend_from_slice(&view.raw().to_le_bytes());
            write_str(&mut out, detail)?;
        }
        RendererToKernel::FrameReady {
            view,
            nav,
            frame,
            copied,
            damage,
        } => {
            out.push(20);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&frame.raw().to_le_bytes());
            out.extend_from_slice(&copied.to_le_bytes());
            let count = u16::try_from(damage.len()).map_err(|_| WireError::BlobTooLong)?;
            out.extend_from_slice(&count.to_le_bytes());
            for (x, y, w, h) in damage {
                for value in [x, y, w, h] {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        RendererToKernel::InputDone {
            view,
            nav,
            request,
            changed,
            painted,
        } => {
            out.push(17);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            out.push(u8::from(*changed));
            out.push(u8::from(*painted));
        }
        RendererToKernel::AccessibilityDone {
            view,
            nav,
            request,
            nodes,
        } => {
            out.push(21);
            out.extend_from_slice(&view.raw().to_le_bytes());
            out.extend_from_slice(&nav.raw().to_le_bytes());
            out.extend_from_slice(&request.to_le_bytes());
            let count = u16::try_from(nodes.len()).map_err(|_| WireError::BlobTooLong)?;
            if usize::from(count) > MAX_A11Y_NODES {
                return Err(WireError::BlobTooLong);
            }
            out.extend_from_slice(&count.to_le_bytes());
            for node in nodes {
                out.extend_from_slice(&node.id.to_le_bytes());
                write_str(&mut out, &node.role)?;
                out.push(node.level);
                write_blob(&mut out, node.name.as_bytes(), MAX_A11Y_TEXT_BYTES)?;
                write_blob(&mut out, node.description.as_bytes(), MAX_A11Y_TEXT_BYTES)?;
                write_str(&mut out, &node.dom_id)?;
                out.push(u8::from(node.focused));
                write_f32(&mut out, node.x);
                write_f32(&mut out, node.y);
                write_f32(&mut out, node.width);
                write_f32(&mut out, node.height);
            }
        }
    }

    if out.len() > MAX_MESSAGE_BYTES {
        return Err(WireError::FrameTooLarge);
    }
    Ok(out)
}

/// Decodes a [`RendererToKernel`] message with total bounds and invariant validation.
///
/// # Errors
/// Returns [`WireError`] on any malformed, truncated, or oversized input.
#[allow(clippy::too_many_lines)]
pub fn decode_renderer_message(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    let (tag, mut reader) = Reader::begin(bytes, &RENDERER_HANDSHAKE_TAGS)?;
    let msg = match tag {
        1 => RendererToKernel::HelloAck {
            accepted_version: reader.read_u16()?,
        },
        2 => RendererToKernel::Reject {
            min_version: reader.read_u16()?,
            max_version: reader.read_u16()?,
        },
        3 => RendererToKernel::RendererReady {
            process_id: ProcessId::new(reader.read_u64()?),
            sandbox_enforced: reader.read_bool()?,
        },
        4 => {
            let scheme = reader.read_str()?;
            let host = reader.read_str()?;
            RendererToKernel::SiteAssigned {
                site: decode_canonical_site(scheme, host)?,
            }
        }
        5 => RendererToKernel::DocLoaded {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            dom_mutations: reader.read_u32()?,
            script_errors: reader.read_u16()?,
            elapsed_us: reader.read_u64()?,
        },
        6 => RendererToKernel::FrameHeader {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            frame: decode_frame_seq(reader.read_u64()?)?,
            width: reader.read_u32()?,
            height: reader.read_u32()?,
            stride: reader.read_u32()?,
            format: decode_pixel_format(reader.read_u8()?)?,
            total_bytes: reader.read_u32()?,
            chunks: reader.read_u16()?,
            damage: DamageRect {
                x: reader.read_u32()?,
                y: reader.read_u32()?,
                width: reader.read_u32()?,
                height: reader.read_u32()?,
            },
            paint_kind: reader.read_u8()?,
        },
        7 => RendererToKernel::FrameChunk {
            view: decode_view(reader.read_u64()?)?,
            frame: decode_frame_seq(reader.read_u64()?)?,
            index: reader.read_u16()?,
            bytes: reader.read_blob(MAX_CHUNK_BYTES)?.to_vec(),
        },
        8 => RendererToKernel::TickDone {
            view: decode_view(reader.read_u64()?)?,
            task: decode_task(reader.read_u64()?)?,
            dom_mutations: reader.read_u32()?,
            painted: reader.read_bool()?,
        },
        9 => RendererToKernel::Cancelled {
            task: decode_task(reader.read_u64()?)?,
            request: reader.read_u64()?,
        },
        10 => RendererToKernel::Error {
            code: decode_error_code(reader.read_u8()?)?,
            request: reader.read_u64()?,
            detail: reader.read_str()?.to_owned(),
        },
        11 => RendererToKernel::Pong {
            nonce: reader.read_u64()?,
        },
        12 => RendererToKernel::ShuttingDown {
            reason: decode_shutdown_reason(reader.read_u8()?)?,
        },
        13 => RendererToKernel::EvalDone {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            task: decode_task(reader.read_u64()?)?,
            request: decode_request(reader.read_u64()?)?,
            dom_mutations: reader.read_u32()?,
            painted: reader.read_bool()?,
            value: reader.read_blob_str(MAX_EXPR_BYTES)?.to_owned(),
        },
        14 => RendererToKernel::HitTestDone {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            found: reader.read_bool()?,
            tag: reader.read_str()?.to_owned(),
            dom_id: reader.read_str()?.to_owned(),
            href: reader.read_str()?.to_owned(),
            x: reader.read_f32()?,
            y: reader.read_f32()?,
            width: reader.read_f32()?,
            height: reader.read_f32()?,
        },
        15 => {
            let view = decode_view(reader.read_u64()?)?;
            let nav = NavId::new(reader.read_u64()?);
            let request = decode_request(reader.read_u64()?)?;
            let count = usize::from(reader.read_u16()?);
            let mut stops = Vec::with_capacity(count);
            for _ in 0..count {
                stops.push((reader.read_u32()?, reader.read_str()?.to_owned()));
            }
            RendererToKernel::FocusablesDone {
                view,
                nav,
                request,
                stops,
            }
        }
        16 => RendererToKernel::VisibleTextDone {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            text: reader.read_blob_str(MAX_EXPR_BYTES)?.to_owned(),
        },
        18 => RendererToKernel::RingAttached {
            view: decode_view(reader.read_u64()?)?,
            name: reader.read_str()?.to_owned(),
            bytes: reader.read_u32()?,
        },
        19 => RendererToKernel::RingFailed {
            view: decode_view(reader.read_u64()?)?,
            detail: reader.read_str()?.to_owned(),
        },
        20 => {
            let view = decode_view(reader.read_u64()?)?;
            let nav = NavId::new(reader.read_u64()?);
            let frame = decode_frame_seq(reader.read_u64()?)?;
            let copied = reader.read_u32()?;
            let count = usize::from(reader.read_u16()?);
            if count > MAX_RING_DAMAGE {
                return Err(WireError::BlobTooLong);
            }
            let mut damage = Vec::with_capacity(count);
            for _ in 0..count {
                damage.push((
                    reader.read_u32()?,
                    reader.read_u32()?,
                    reader.read_u32()?,
                    reader.read_u32()?,
                ));
            }
            RendererToKernel::FrameReady {
                view,
                nav,
                frame,
                copied,
                damage,
            }
        }
        17 => RendererToKernel::InputDone {
            view: decode_view(reader.read_u64()?)?,
            nav: NavId::new(reader.read_u64()?),
            request: decode_request(reader.read_u64()?)?,
            changed: reader.read_bool()?,
            painted: reader.read_bool()?,
        },
        21 => {
            let view = decode_view(reader.read_u64()?)?;
            let nav = NavId::new(reader.read_u64()?);
            let request = decode_request(reader.read_u64()?)?;
            let count = usize::from(reader.read_u16()?);
            if count > MAX_A11Y_NODES {
                return Err(WireError::BlobTooLong);
            }
            let mut nodes = Vec::with_capacity(count);
            for _ in 0..count {
                nodes.push(A11yNode {
                    id: reader.read_u32()?,
                    role: reader.read_str()?.to_owned(),
                    level: reader.read_u8()?,
                    name: reader.read_blob_str(MAX_A11Y_TEXT_BYTES)?.to_owned(),
                    description: reader.read_blob_str(MAX_A11Y_TEXT_BYTES)?.to_owned(),
                    dom_id: reader.read_str()?.to_owned(),
                    focused: reader.read_bool()?,
                    x: reader.read_f32()?,
                    y: reader.read_f32()?,
                    width: reader.read_f32()?,
                    height: reader.read_f32()?,
                });
            }
            RendererToKernel::AccessibilityDone {
                view,
                nav,
                request,
                nodes,
            }
        }
        other => return Err(WireError::UnknownTag(other)),
    };
    reader.finish()?;
    match msg {
        RendererToKernel::Reject {
            min_version,
            max_version,
        } if min_version > max_version => Err(WireError::EmptyVersionRange),
        _ => Ok(msg),
    }
}

fn decode_pointer_kind(byte: u8) -> Result<PointerKind, WireError> {
    match byte {
        0 => Ok(PointerKind::Down),
        1 => Ok(PointerKind::Up),
        2 => Ok(PointerKind::Move),
        3 => Ok(PointerKind::Wheel),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn decode_key_kind(byte: u8) -> Result<KeyKind, WireError> {
    match byte {
        0 => Ok(KeyKind::Down),
        1 => Ok(KeyKind::Up),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn decode_ime_kind(byte: u8) -> Result<ImeKind, WireError> {
    match byte {
        0 => Ok(ImeKind::Preedit),
        1 => Ok(ImeKind::Commit),
        2 => Ok(ImeKind::Cancel),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn write_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

fn decode_request(raw: u64) -> Result<u64, WireError> {
    if raw == 0 {
        return Err(WireError::InvalidDomainValue);
    }
    Ok(raw)
}

fn decode_view(raw: u64) -> Result<ViewId, WireError> {
    ViewId::new(raw).ok_or(WireError::InvalidDomainValue)
}

fn decode_task(raw: u64) -> Result<TaskId, WireError> {
    TaskId::new(raw).ok_or(WireError::InvalidDomainValue)
}

fn decode_frame_seq(raw: u64) -> Result<FrameSeq, WireError> {
    FrameSeq::new(raw).ok_or(WireError::InvalidDomainValue)
}

fn decode_shutdown_reason(byte: u8) -> Result<ShutdownReason, WireError> {
    match byte {
        0 => Ok(ShutdownReason::Clean),
        1 => Ok(ShutdownReason::Restart),
        2 => Ok(ShutdownReason::ParentExit),
        3 => Ok(ShutdownReason::ProtocolViolation),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn decode_error_code(byte: u8) -> Result<ErrorCode, WireError> {
    match byte {
        0 => Ok(ErrorCode::UnexpectedMessage),
        1 => Ok(ErrorCode::UnknownView),
        2 => Ok(ErrorCode::TooManyViews),
        3 => Ok(ErrorCode::TooManyChunks),
        4 => Ok(ErrorCode::SequenceMismatch),
        5 => Ok(ErrorCode::RenderFailed),
        6 => Ok(ErrorCode::PayloadTooLarge),
        7 => Ok(ErrorCode::Cancelled),
        8 => Ok(ErrorCode::QueueFull),
        9 => Ok(ErrorCode::StaleGeneration),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn decode_pixel_format(byte: u8) -> Result<PixelFormat, WireError> {
    match byte {
        0 => Ok(PixelFormat::Rgba8),
        other => Err(WireError::UnknownVariant(other)),
    }
}

fn decode_canonical_site(scheme: &str, host: &str) -> Result<SiteKey, WireError> {
    let site = SiteKey::new(scheme, host).map_err(|_| WireError::InvalidDomainValue)?;
    if site.scheme() != scheme || site.host() != host {
        return Err(WireError::InvalidDomainValue);
    }
    Ok(site)
}

fn write_str(out: &mut Vec<u8>, value: &str) -> Result<(), WireError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(WireError::StringTooLong);
    }
    let len = u32::try_from(value.len()).map_err(|_| WireError::StringTooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn write_blob(out: &mut Vec<u8>, value: &[u8], max: usize) -> Result<(), WireError> {
    if value.len() > max {
        return Err(WireError::BlobTooLong);
    }
    let len = u32::try_from(value.len()).map_err(|_| WireError::BlobTooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value);
    Ok(())
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn begin(bytes: &'a [u8], handshake_tags: &[u8]) -> Result<(u8, Self), WireError> {
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(WireError::FrameTooLarge);
        }
        if bytes.len() < HEADER_BYTES {
            return Err(WireError::UnexpectedEof);
        }
        let version = u16::from_le_bytes([bytes[0], bytes[1]]);
        let tag = bytes[2];
        if version != PROTOCOL_VERSION && !handshake_tags.contains(&tag) {
            return Err(WireError::UnsupportedVersion(version));
        }
        Ok((
            tag,
            Self {
                bytes,
                offset: HEADER_BYTES,
            },
        ))
    }

    fn begin_any_version(bytes: &'a [u8]) -> Result<(u16, Self), WireError> {
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(WireError::FrameTooLarge);
        }
        let version = header_version(bytes)?;
        if bytes.len() < HEADER_BYTES {
            return Err(WireError::UnexpectedEof);
        }
        Ok((version, Self { bytes, offset: 2 }))
    }

    fn read_str_u16(&mut self) -> Result<&'a str, WireError> {
        let len = usize::from(self.read_u16()?);
        if len > MAX_STRING_BYTES {
            return Err(WireError::StringTooLong);
        }
        let raw = self.take(len)?;
        std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(WireError::UnexpectedEof)?;
        let slice = self
            .bytes
            .get(self.offset..end)
            .ok_or(WireError::UnexpectedEof)?;
        self.offset = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool, WireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(WireError::UnknownVariant(other)),
        }
    }

    fn read_u16(&mut self) -> Result<u16, WireError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, WireError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_f32(&mut self) -> Result<f32, WireError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    fn read_i32(&mut self) -> Result<i32, WireError> {
        Ok(self.read_u32()?.cast_signed())
    }

    fn read_u64(&mut self) -> Result<u64, WireError> {
        let s = self.take(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_str(&mut self) -> Result<&'a str, WireError> {
        let len = self.read_u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(WireError::StringTooLong);
        }
        let raw = self.take(len)?;
        std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8)
    }

    fn read_blob(&mut self, max: usize) -> Result<&'a [u8], WireError> {
        let len = self.read_u32()? as usize;
        if len > max {
            return Err(WireError::BlobTooLong);
        }
        self.take(len)
    }

    fn read_blob_str(&mut self, max: usize) -> Result<&'a str, WireError> {
        let raw = self.read_blob(max)?;
        std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8)
    }

    fn finish(self) -> Result<(), WireError> {
        if self.offset != self.bytes.len() {
            return Err(WireError::TrailingBytes);
        }
        Ok(())
    }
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
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&PROTOCOL_LEGACY_VERSION.to_le_bytes());
    match msg {
        KernelToRenderer::InitRenderer {
            process_id,
            protocol_version,
        } => {
            out.push(1);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.extend_from_slice(&protocol_version.to_le_bytes());
        }
        KernelToRenderer::AssignSite {
            partition_id,
            site,
            capability_token,
        } => {
            out.push(2);
            out.extend_from_slice(&partition_id.raw().to_le_bytes());
            write_str_u16(&mut out, site.scheme())?;
            write_str_u16(&mut out, site.host())?;
            out.extend_from_slice(&capability_token.raw().to_le_bytes());
        }
        KernelToRenderer::Ping { nonce } => {
            out.push(3);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        KernelToRenderer::Shutdown { .. } => out.push(4),
        _ => return Err(WireError::UnknownTag(0)),
    }
    Ok(out)
}

/// Decodes a v1 [`KernelToRenderer`] message.
///
/// v1 predates negotiation and differs on the wire only in string framing
/// (`u16` length) and in having no view, document or frame messages. Anything
/// newer is rejected as [`WireError::UnknownTag`].
///
/// # Errors
/// Returns [`WireError`] on any malformed or non-v1 input.
pub fn decode_kernel_message_v1(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    let (_, mut reader) = Reader::begin_any_version(bytes)?;
    let msg = match reader.read_u8()? {
        1 => KernelToRenderer::InitRenderer {
            process_id: ProcessId::new(reader.read_u64()?),
            protocol_version: reader.read_u16()?,
        },
        2 => {
            let partition_id = StoragePartitionId::new(reader.read_u64()?);
            let scheme = reader.read_str_u16()?;
            let host = reader.read_str_u16()?;
            let site = decode_canonical_site(scheme, host)?;
            let capability_token =
                CapabilityToken::new(reader.read_u64()?).ok_or(WireError::InvalidDomainValue)?;
            KernelToRenderer::AssignSite {
                partition_id,
                site,
                capability_token,
            }
        }
        3 => KernelToRenderer::Ping {
            nonce: reader.read_u64()?,
        },
        4 => KernelToRenderer::Shutdown {
            reason: ShutdownReason::Clean,
        },
        other => return Err(WireError::UnknownTag(other)),
    };
    reader.finish()?;
    Ok(msg)
}

/// Decodes either a v1 message or a current one, choosing by header version.
///
/// # Errors
/// Returns [`WireError::UnsupportedVersion`] for a version this revision does not
/// speak.
pub fn decode_kernel_message_any(bytes: &[u8]) -> Result<KernelToRenderer, WireError> {
    match header_version(bytes)? {
        PROTOCOL_LEGACY_VERSION => decode_kernel_message_v1(bytes),
        PROTOCOL_MIN_VERSION..=PROTOCOL_MAX_VERSION => decode_kernel_message(bytes),
        other => Err(WireError::UnsupportedVersion(other)),
    }
}

/// Encodes a [`RendererToKernel`] message at the given wire version.
///
/// Only the lifecycle messages exist at [`PROTOCOL_LEGACY_VERSION`]; asking for
/// another one there is a [`WireError::UnknownTag`].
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
    let mut out = Vec::with_capacity(32);
    out.extend_from_slice(&PROTOCOL_LEGACY_VERSION.to_le_bytes());
    match msg {
        RendererToKernel::RendererReady {
            process_id,
            sandbox_enforced,
        } => {
            out.push(1);
            out.extend_from_slice(&process_id.raw().to_le_bytes());
            out.push(u8::from(*sandbox_enforced));
        }
        RendererToKernel::SiteAssigned { site } => {
            out.push(2);
            write_str_u16(&mut out, site.scheme())?;
            write_str_u16(&mut out, site.host())?;
        }
        RendererToKernel::Pong { nonce } => {
            out.push(3);
            out.extend_from_slice(&nonce.to_le_bytes());
        }
        RendererToKernel::ShuttingDown { .. } => out.push(4),
        other => {
            let _ = other;
            return Err(WireError::UnknownTag(0));
        }
    }
    Ok(out)
}

/// Decodes a v1 [`RendererToKernel`] message.
///
/// # Errors
/// Returns [`WireError`] on any malformed or non-v1 input.
pub fn decode_renderer_message_v1(bytes: &[u8]) -> Result<RendererToKernel, WireError> {
    let (_, mut reader) = Reader::begin_any_version(bytes)?;
    let msg = match reader.read_u8()? {
        1 => RendererToKernel::RendererReady {
            process_id: ProcessId::new(reader.read_u64()?),
            sandbox_enforced: reader.read_bool()?,
        },
        2 => {
            let scheme = reader.read_str_u16()?;
            let host = reader.read_str_u16()?;
            RendererToKernel::SiteAssigned {
                site: decode_canonical_site(scheme, host)?,
            }
        }
        3 => RendererToKernel::Pong {
            nonce: reader.read_u64()?,
        },
        4 => RendererToKernel::ShuttingDown {
            reason: ShutdownReason::Clean,
        },
        other => return Err(WireError::UnknownTag(other)),
    };
    reader.finish()?;
    Ok(msg)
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

fn write_str_u16(out: &mut Vec<u8>, value: &str) -> Result<(), WireError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(WireError::StringTooLong);
    }
    let len = u16::try_from(value.len()).map_err(|_| WireError::StringTooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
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
                task: task()?,
                now_ms: 99,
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
            KernelToRenderer::DestroyView { view: view()? },
            KernelToRenderer::Accessibility {
                view: view()?,
                nav: NavId::new(3),
                request: 7,
            },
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
                task: task()?,
                dom_mutations: 0,
                painted: true,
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
                stops: vec![(1, "a#next".to_owned()), (2, "input#q".to_owned())],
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
                    focused: true,
                    x: 1.0,
                    y: 2.0,
                    width: 30.0,
                    height: 12.0,
                }],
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
        assert_eq!(decode_kernel_message(&[]), Err(WireError::UnexpectedEof));
        assert_eq!(
            decode_kernel_message(&[99, 0, 11, 0]),
            Err(WireError::UnsupportedVersion(99))
        );
        // Current header with an unknown tag. A v1 header decodes only through
        // `decode_kernel_message_any`, which is the entry point peers use.
        assert_eq!(
            decode_kernel_message(&[4, 0, 250]),
            Err(WireError::UnknownTag(250))
        );
        assert_eq!(
            decode_kernel_message_any(&[4, 0, 250]),
            Err(WireError::UnknownTag(250))
        );
        assert_eq!(
            decode_kernel_message_any(&[7, 0, 4]),
            Err(WireError::UnsupportedVersion(7))
        );
        assert_eq!(
            decode_kernel_message(&[4, 0, 11, 0, 0xFF]),
            Err(WireError::TrailingBytes)
        );
        // Non-boolean byte for sandbox_enforced.
        assert_eq!(
            decode_renderer_message(&[4, 0, 3, 1, 0, 0, 0, 0, 0, 0, 0, 2]),
            Err(WireError::UnknownVariant(2))
        );
        // Zero view id.
        assert_eq!(
            decode_kernel_message(&[
                4, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0
            ]),
            Err(WireError::InvalidDomainValue)
        );
        // An accessibility scan larger than the wire bound is refused before
        // any node is read.
        let mut oversized = vec![4, 0, 21];
        oversized.extend_from_slice(&9_u64.to_le_bytes());
        oversized.extend_from_slice(&1_u64.to_le_bytes());
        oversized.extend_from_slice(&7_u64.to_le_bytes());
        oversized.extend_from_slice(
            &u16::try_from(MAX_A11Y_NODES + 1)
                .unwrap_or(u16::MAX)
                .to_le_bytes(),
        );
        assert_eq!(
            decode_renderer_message(&oversized),
            Err(WireError::BlobTooLong)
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
