//! Input, ownership, and delegate request records.
//!
//! Input is delivered on the owner thread and never waits for IPC: the caller
//! passes a value, the engine applies it to the live document, and the result
//! comes back synchronously with an explicit consumed/prevented report. A
//! delegate is never re-entered: the host takes the delegate out of its cell,
//! asks it, puts it back, and only then mutates view state — so a delegate that
//! wants engine data records a flag instead of calling back in.
//!
//! Ownership rules:
//! - commands are owned by the view that submitted them, and are settled once;
//! - pointer capture is owned by one view at a time and is revoked on destroy;
//! - IME marked text is owned by the composition, not the page;
//! - prompts and downloads are owned by a request ID until answered or cancelled.
//!
//! Spec: Aux Engine SPEC §21 (`ViewDelegate`); Moonshot 03 contract row "Input
//! and delegates" (explicit ownership of commands, pointer capture, IME marked
//! text, selection, shortcuts, prompts, downloads; trusted origin, frame, gesture
//! context and cancellation; no synchronous IPC waits or reentrant mutable app
//! calls on the UI thread).

use super::ids::{CommandId, SurfaceGeneration, ViewHandle};

/// Opaque handle to one node the host hit-tested.
///
/// Both parts are engine values, not addresses: the host stores them in its own
/// hit-test cache, and the DOM's slot generation catches a stale one.
///
/// A target is only meaningful for the document it was found in. After a commit,
/// a surface rebind, or a recovery the host re-resolves targets instead of
/// reusing cached ones ([`ViewEvent::Recovered`](super::ViewEvent::Recovered)
/// and [`Event`](super::Event) correlation are the signals).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HitTarget {
    index: u32,
    generation: u32,
}

impl HitTarget {
    /// Builds a target from a node index and its generation.
    #[must_use]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    /// Dense node index.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.index
    }

    /// Node generation.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }

    /// The engine slot this names.
    #[must_use]
    pub(crate) const fn to_slot(self) -> ae_base::NodeSlot {
        ae_base::NodeSlot::new(self.index, self.generation)
    }
}

/// One accessible node the platform bridge can attach to.
///
/// The target is live at the moment it was produced; a later document commit
/// invalidates it and the bridge asks again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleHandle {
    /// Node it refers to.
    pub target: HitTarget,
    /// Depth in the accessibility tree (0 is the root object).
    pub depth: u16,
    /// Lowercase role, for example `"button"`.
    pub role: String,
    /// Accessible name, possibly empty.
    pub name: String,
    /// Accessible description, possibly empty.
    pub description: String,
}

/// Keyboard modifiers held during a gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Modifiers {
    /// Shift.
    pub shift: bool,
    /// Control.
    pub control: bool,
    /// Alt / Option.
    pub alt: bool,
    /// Command / Meta.
    pub meta: bool,
}

impl Modifiers {
    /// No modifiers.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            shift: false,
            control: false,
            alt: false,
            meta: false,
        }
    }

    /// Command (macOS) or Control (elsewhere) — the accelerator modifier.
    #[must_use]
    pub const fn accelerator(self, platform_is_mac: bool) -> bool {
        if platform_is_mac {
            self.meta
        } else {
            self.control
        }
    }
}

/// Which pointer button a gesture used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerButton {
    /// Left / primary.
    Primary,
    /// Right / secondary.
    Secondary,
    /// Middle / auxiliary.
    Middle,
}

impl PointerButton {
    /// `MouseEvent.button` value (UI Events §5.2).
    #[must_use]
    pub const fn dom_button(self) -> u16 {
        match self {
            Self::Primary => 0,
            Self::Secondary => 2,
            Self::Middle => 1,
        }
    }
}

/// How a gesture reached the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSource {
    /// Synthesised from a real OS event in the host.
    Host,
    /// Replayed from a recording (trusted for activation but marked as replay).
    Replay,
    /// Dispatched by page script.
    Page,
}

/// Where an input event came from, in engine terms.
///
/// The host builds this; a page can never forge it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GestureContext {
    /// Trusted origin of the committed document, if any.
    pub origin: String,
    /// Committed document the event applies to.
    pub document: u64,
    /// Surface generation the hit test was performed against.
    pub surface_generation: SurfaceGeneration,
    /// Modifiers held.
    pub modifiers: Modifiers,
    /// Source of the event.
    pub source: InputSource,
}

/// One input event from the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// Pointer went down on `target`, which the host hit-tested.
    PointerDown {
        /// Hit node, or `None` when the host hit empty canvas.
        target: Option<HitTarget>,
        /// Client x in device-independent points.
        x: i32,
        /// Client y in device-independent points.
        y: i32,
        /// Button.
        button: PointerButton,
    },
    /// Pointer moved with the button held (or hovering when no capture is held).
    PointerMove {
        /// Client x.
        x: i32,
        /// Client y.
        y: i32,
    },
    /// Pointer went up.
    PointerUp {
        /// Client x.
        x: i32,
        /// Client y.
        y: i32,
        /// Button.
        button: PointerButton,
    },
    /// The host cancelled the gesture (window deactivation, drag out, scroll steal).
    PointerCancel,
    /// Printable text committed by the host's key handling.
    Text {
        /// Text to insert.
        text: String,
    },
    /// A non-printing key.
    Key {
        /// `KeyboardEvent.key` value, for example `"Backspace"` or `"ArrowDown"`.
        key: String,
        /// Modifiers held.
        modifiers: Modifiers,
    },
    /// An IME composition began.
    ImeStart,
    /// Marked text changed inside the composition.
    ImeUpdate {
        /// Currently marked text.
        text: String,
    },
    /// The composition committed; marked text becomes document text.
    ImeCommit,
    /// The composition was cancelled; marked text is discarded.
    ImeCancel,
    /// The host set an explicit selection.
    Select {
        /// Selection start node.
        start: HitTarget,
        /// Start offset.
        start_offset: u32,
        /// Selection end node.
        end: HitTarget,
        /// End offset.
        end_offset: u32,
    },
    /// Focus moved to `target` (`None` clears focus).
    Focus {
        /// Newly focused node.
        target: Option<HitTarget>,
    },
}

/// What the engine did with an input event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputReport {
    /// A page listener called `preventDefault()` (the host must not run the
    /// default action, for example an accelerator).
    pub prevented: bool,
    /// Pointer capture is currently held by this view.
    pub capture_held: bool,
    /// Marked text after the event, when a composition is active.
    pub marked_text: Option<String>,
    /// The shortcut that matched and was not consumed by the page.
    pub shortcut: Option<ShortcutAction>,
}

impl InputReport {
    /// Report for an event that changed nothing.
    #[must_use]
    pub const fn idle() -> Self {
        Self {
            prevented: false,
            capture_held: false,
            marked_text: None,
            shortcut: None,
        }
    }
}

/// A host shortcut the engine recognises.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShortcutAction {
    /// Go back.
    Back,
    /// Go forward.
    Forward,
    /// Reload.
    Reload,
    /// Stop loading.
    Stop,
    /// Close the view.
    Close,
    /// Focus the address field.
    FocusAddress,
    /// Host-defined action name.
    Custom(String),
}

impl ShortcutAction {
    /// Label for diagnostics.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
            Self::Stop => "stop",
            Self::Close => "close",
            Self::FocusAddress => "focus_address",
            Self::Custom(name) => name,
        }
    }
}

/// Why a prompt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOutcome {
    /// The delegate or host granted it.
    Granted,
    /// Denied.
    Denied,
    /// Withdrawn because the view closed, navigated, or the renderer restarted.
    Cancelled,
}

impl PromptOutcome {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Why a pending request was revoked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeReason {
    /// The view was destroyed.
    Destroyed,
    /// The host closed the tab.
    Closed,
    /// The view slot was replaced by a new generation.
    Replaced,
    /// A navigation committed a different document.
    Navigated,
    /// The renderer process restarted or exited.
    RendererRestart,
    /// The host closed the whole engine.
    Shutdown,
    /// The host cancelled explicitly.
    Cancelled(String),
}

impl RevokeReason {
    /// Label for diagnostics and event payloads.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Destroyed => "destroyed",
            Self::Closed => "closed",
            Self::Replaced => "replaced",
            Self::Navigated => "navigated",
            Self::RendererRestart => "renderer_restart",
            Self::Shutdown => "shutdown",
            Self::Cancelled(reason) => reason,
        }
    }
}

/// A command that is still outstanding for one view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    /// A navigation request.
    Navigation,
    /// A script evaluation.
    Evaluate,
    /// A timer/animation tick.
    Tick,
}

impl CommandKind {
    /// Label for diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Navigation => "navigation",
            Self::Evaluate => "evaluate",
            Self::Tick => "tick",
        }
    }
}

/// Tracking record for one outstanding command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingCommand {
    view: ViewHandle,
    kind: CommandKind,
    command: CommandId,
}

impl PendingCommand {
    /// Builds a record.
    #[must_use]
    pub const fn new(view: ViewHandle, kind: CommandKind, command: CommandId) -> Self {
        Self {
            view,
            kind,
            command,
        }
    }

    /// Owning view.
    #[must_use]
    pub const fn view(self) -> ViewHandle {
        self.view
    }

    /// Command kind.
    #[must_use]
    pub const fn kind(self) -> CommandKind {
        self.kind
    }

    /// Command identity.
    #[must_use]
    pub const fn command(self) -> CommandId {
        self.command
    }
}
