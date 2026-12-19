//! Events the host drains, and the correlation record every event carries.
//!
//! Events are values in a bounded queue owned by the [`Host`](super::Host). Each
//! carries the view handle (with generation), the navigation and document it
//! belongs to, and a host-monotonic timestamp, so a host can tell a frame for the
//! old document from one for the new document without asking the engine.
//!
//! Terminal rules: a navigation emits `started`, `redirected` as needed,
//! `committed` (or `same_document`), and exactly one terminal record. A second
//! terminal for the same command is rejected at the API, not silently ignored.
//!
//! Spec: Moonshot 03 contract rows "Command → Event" and "Diagnostics".

use super::delegate::{NavigationGeneration, PromptKind};
use super::error::{FrameReject, HostError};
use super::ids::{
    CommandId, DownloadId, FrameId, LayoutId, NavigationId, PresentationId, PromptId,
    SurfaceGeneration, TaskId, ViewHandle,
};
use super::input::{CommandKind, PromptOutcome, RevokeReason, ShortcutAction};
use super::surface::PixelExtent;

/// Everything an event is correlated with.
///
/// Rendered as `v:<view>/<gen> nav:<n> cmd:<c> doc:<d> frame:<f>`; absent parts
/// read as `-`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Correlation {
    /// View (with generation).
    pub view: ViewIdLabel,
    /// Navigation identity.
    pub navigation: Option<NavigationId>,
    /// Command identity.
    pub command: Option<CommandId>,
    /// Document identity.
    pub document: Option<u64>,
    /// Frame identity.
    pub frame: Option<FrameId>,
    /// Script task identity.
    pub task: Option<TaskId>,
    /// Layout pass identity.
    pub layout: Option<LayoutId>,
    /// Presentation identity.
    pub presentation: Option<PresentationId>,
}

/// View identity as it appears in a correlation record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewIdLabel {
    /// Slot number.
    pub view: u32,
    /// Generation.
    pub generation: u32,
}

impl ViewIdLabel {
    /// Projects a handle.
    #[must_use]
    pub const fn of(handle: ViewHandle) -> Self {
        Self {
            view: handle.view_id().raw(),
            generation: handle.generation().raw(),
        }
    }
}

impl Correlation {
    /// Correlation for a view alone.
    #[must_use]
    pub const fn of_view(handle: ViewHandle) -> Self {
        Self {
            view: ViewIdLabel::of(handle),
            navigation: None,
            command: None,
            document: None,
            frame: None,
            task: None,
            layout: None,
            presentation: None,
        }
    }

    /// Attaches a command.
    #[must_use]
    pub const fn with_command(mut self, command: CommandId) -> Self {
        self.command = Some(command);
        self
    }

    /// Attaches a navigation.
    #[must_use]
    pub const fn with_navigation(mut self, navigation: NavigationId) -> Self {
        self.navigation = Some(navigation);
        self
    }

    /// Attaches a document.
    #[must_use]
    pub const fn with_document(mut self, document: u64) -> Self {
        self.document = Some(document);
        self
    }

    /// Attaches a frame.
    #[must_use]
    pub const fn with_frame(mut self, frame: FrameId) -> Self {
        self.frame = Some(frame);
        self
    }

    /// Attaches a layout pass.
    #[must_use]
    pub const fn with_layout(mut self, layout: LayoutId) -> Self {
        self.layout = Some(layout);
        self
    }

    /// Attaches a presentation.
    #[must_use]
    pub const fn with_presentation(mut self, presentation: PresentationId) -> Self {
        self.presentation = Some(presentation);
        self
    }
}

impl std::fmt::Display for Correlation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "v:{}/{gen}",
            self.view.view,
            gen = self.view.generation
        )?;
        write_opt(formatter, " nav:", self.navigation.map(NavigationId::raw))?;
        write_opt(formatter, " cmd:", self.command.map(CommandId::raw))?;
        write_opt(formatter, " doc:", self.document)?;
        write_opt(formatter, " frame:", self.frame.map(FrameId::raw))?;
        write_opt(formatter, " task:", self.task.map(TaskId::raw))?;
        write_opt(formatter, " layout:", self.layout.map(LayoutId::raw))?;
        write_opt(
            formatter,
            " present:",
            self.presentation.map(PresentationId::raw),
        )
    }
}

fn write_opt(
    formatter: &mut std::fmt::Formatter<'_>,
    prefix: &str,
    value: Option<u64>,
) -> std::fmt::Result {
    match value {
        Some(number) => write!(formatter, "{prefix}{number}"),
        None => formatter.write_str(prefix.trim_end()),
    }
}

/// One ordered step of a navigation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationStep {
    /// The request was accepted and dispatch began.
    Started {
        /// `true` when the load only changes the fragment/document in place.
        same_document: bool,
        /// Redacted URL.
        url_redacted: String,
        /// Renderer PID that will run it, when known.
        renderer_pid: Option<u32>,
    },
    /// A redirect hop was followed.
    Redirected {
        /// Redacted URL left behind.
        from_redacted: String,
        /// Redacted URL entered.
        to_redacted: String,
        /// 1-based hop number.
        hop: u8,
    },
    /// The document committed, replacing the previous one.
    Committed {
        /// New document identity.
        document: u64,
        /// Redacted final URL.
        url_redacted: String,
        /// No document body was supplied, so the previous DOM is still live.
        empty: bool,
    },
    /// A same-document navigation committed (fragment, `pushState`).
    SameDocument {
        /// Redacted URL.
        url_redacted: String,
    },
    /// The first frame of the committed document was presented.
    FirstPaint {
        /// Presented frame.
        frame: FrameId,
    },
    /// The single terminal record.
    Terminal {
        /// How it ended.
        outcome: NavigationOutcome,
    },
}

/// How a navigation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationOutcome {
    /// Committed and painted.
    Painted,
    /// Committed but never presented before it was replaced.
    CommittedOnly,
    /// Committed without a document body; the previous DOM is still live.
    CommittedEmpty,
    /// Failed.
    Failed {
        /// Short error label.
        label: String,
        /// Redacted detail.
        detail: String,
    },
    /// Superseded by a newer navigation.
    Superseded,
    /// Cancelled by the host or a traversal.
    Cancelled {
        /// Why.
        reason: RevokeReason,
    },
    /// The renderer exited.
    RendererLost {
        /// Renderer PID.
        pid: u32,
    },
    /// The view or host closed.
    Closed,
}

impl NavigationOutcome {
    /// Whether this is a failure.
    #[must_use]
    pub const fn is_failure(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::RendererLost { .. })
    }

    /// Label for counters.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Painted => "painted",
            Self::CommittedOnly => "committed_only",
            Self::CommittedEmpty => "committed_empty",
            Self::Failed { label, .. } => label,
            Self::Superseded => "superseded",
            Self::Cancelled { reason } => reason.label(),
            Self::RendererLost { .. } => "renderer_lost",
            Self::Closed => "closed",
        }
    }
}

/// A navigation event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationRecord {
    /// Command that owns the navigation.
    pub command: CommandId,
    /// Navigation generation.
    pub navigation: NavigationId,
    /// Document, once one exists.
    pub document: Option<u64>,
    /// The step.
    pub step: NavigationStep,
}

/// A frame event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameEvent {
    /// Accepted into an in-flight slot.
    Accepted {
        /// Frame.
        id: FrameId,
        /// Document.
        document: u64,
        /// Damage rectangles.
        damage: usize,
        /// Byte length.
        bytes: usize,
    },
    /// Coalesced into an existing replaceable frame.
    Coalesced {
        /// Frame that absorbed the update.
        into: FrameId,
        /// Damage rectangles it now carries.
        damage: usize,
    },
    /// Presented by the host compositor.
    Presented {
        /// Frame.
        id: FrameId,
        /// Presentation identity.
        presentation: PresentationId,
    },
    /// Rejected by validation.
    Rejected {
        /// Surface generation the frame named.
        surface: SurfaceGeneration,
        /// Reason.
        reject: FrameReject,
    },
    /// Released; `freed_bytes` is non-zero when the record was freed.
    Released {
        /// Frame.
        id: FrameId,
        /// Bytes reclaimed.
        freed_bytes: usize,
    },
    /// Retired because the surface changed, the renderer exited, or the view
    /// went away. `bytes` stays accounted until the last lease drops.
    Retired {
        /// Frames retired.
        count: usize,
        /// Why.
        reason: RevokeReason,
        /// Bytes still held by the retired frames.
        bytes: usize,
    },
}

/// A surface event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceEvent {
    /// Bound.
    Bound {
        /// New generation.
        generation: SurfaceGeneration,
        /// Pixel extent.
        extent: PixelExtent,
        /// Device scale in milli-units (integer to stay `Eq`).
        scale_milli: u32,
    },
    /// Resized.
    Resized {
        /// New generation.
        generation: SurfaceGeneration,
        /// Pixel extent.
        extent: PixelExtent,
    },
    /// Suspended.
    Suspended,
    /// Reattached.
    Reattached {
        /// New generation.
        generation: SurfaceGeneration,
        /// Pixel extent.
        extent: PixelExtent,
    },
    /// Detached.
    Detached,
}

/// An input event record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputRecord {
    /// Pointer capture was taken.
    CaptureClaimed,
    /// Pointer capture was released.
    CaptureReleased,
    /// An IME composition started.
    CompositionStarted,
    /// Marked text changed.
    MarkedText {
        /// Marked text (redaction is a host concern for passwords).
        text: String,
    },
    /// The composition committed.
    CompositionCommitted,
    /// The composition was cancelled.
    CompositionCancelled {
        /// Why.
        reason: String,
    },
    /// A shortcut matched and the page did not consume it.
    Shortcut {
        /// Action to run.
        action: ShortcutAction,
    },
    /// An input event was rejected.
    Rejected {
        /// Label of the rejection.
        label: String,
    },
}

/// A prompt event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptEvent {
    /// A prompt was raised.
    Requested {
        /// Prompt.
        id: PromptId,
        /// Kind.
        kind: PromptKind,
        /// Subject.
        subject: String,
    },
    /// A prompt was answered.
    Answered {
        /// Prompt.
        id: PromptId,
        /// Outcome.
        outcome: PromptOutcome,
    },
    /// The delegate answered automatically.
    AutoAnswered {
        /// Prompt.
        id: PromptId,
        /// Outcome.
        outcome: PromptOutcome,
    },
}

/// A download event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadEvent {
    /// A download was requested.
    Requested {
        /// Request.
        id: DownloadId,
        /// Redacted URL.
        url_redacted: String,
    },
    /// A download was decided.
    Decided {
        /// Request.
        id: DownloadId,
        /// Accepted.
        accepted: bool,
    },
}

/// A view lifecycle event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewEvent {
    /// The view was created.
    Created {
        /// Partition it belongs to.
        partition: u32,
    },
    /// The view was destroyed.
    Destroyed {
        /// Why.
        reason: RevokeReason,
    },
    /// The view was recovered with a fresh realm.
    Recovered {
        /// Renderer that had exited.
        pid: u32,
        /// New surface generation.
        surface: SurfaceGeneration,
    },
    /// The owning renderer exited; the view is recoverable.
    RenderLost {
        /// Renderer process that exited.
        pid: u32,
    },
    /// A renderer took ownership of the document.
    RendererAttached {
        /// PID.
        pid: u32,
    },
    /// The renderer released the document.
    RendererDetached {
        /// PID.
        pid: u32,
    },
}

/// A command terminal record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTerminal {
    /// Command.
    pub command: CommandId,
    /// Kind.
    pub kind: CommandKind,
    /// `None` for success, otherwise the rejection.
    pub failure: Option<String>,
    /// For a `tick` command, whether any callback ran.
    pub ran: Option<bool>,
}

/// A page event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageEvent {
    /// Script evaluated; `value` is truncated to [`MAX_VALUE_CHARS`].
    Evaluated {
        /// Command.
        command: CommandId,
        /// Serialized value.
        value: String,
        /// `true` when the value was cut.
        truncated: bool,
    },
    /// Page script asked for a navigation (`location.href`, `location.replace`).
    LocationRequested {
        /// Redacted URL.
        url_redacted: String,
        /// `true` for `location.replace`.
        replace: bool,
    },
    /// Timing deadline exited during script execution.
    DeadlineExited {
        /// Command.
        command: CommandId,
        /// Deadline in milliseconds, for the trace.
        budget_ms: u64,
    },
}

/// Longest evaluation value kept in an event.
pub const MAX_VALUE_CHARS: usize = 512;

/// A diagnostic event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticEvent {
    /// A call was rejected.
    Rejected {
        /// Error label.
        label: String,
    },
    /// A message was dropped because the queue was full.
    Dropped {
        /// Dropped event label.
        label: String,
    },
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    /// Navigation step.
    Navigation(NavigationRecord),
    /// Frame lifecycle.
    Frame(FrameEvent),
    /// Surface lifecycle.
    Surface(SurfaceEvent),
    /// Input and capture.
    Input(InputRecord),
    /// Prompt lifecycle.
    Prompt(PromptEvent),
    /// Download lifecycle.
    Download(DownloadEvent),
    /// View lifecycle.
    View(ViewEvent),
    /// Command terminal.
    Command(CommandTerminal),
    /// Page activity.
    Page(PageEvent),
    /// Diagnostics.
    Diagnostic(DiagnosticEvent),
}

/// One queued event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Monotonic queue serial, assigned on push.
    pub serial: u64,
    /// Correlation.
    pub correlation: Correlation,
    /// Host-monotonic microseconds since the engine origin.
    pub ts_us: u64,
    /// Payload.
    pub kind: EventKind,
    /// Site the event belongs to (empty before the first commit).
    pub site: String,
}

impl Event {
    /// One-word label for counters and assertions.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match &self.kind {
            EventKind::Navigation(record) => match record.step {
                NavigationStep::Started { .. } => "nav.started",
                NavigationStep::Redirected { .. } => "nav.redirected",
                NavigationStep::Committed { .. } => "nav.committed",
                NavigationStep::SameDocument { .. } => "nav.same_document",
                NavigationStep::FirstPaint { .. } => "nav.first_paint",
                NavigationStep::Terminal { .. } => "nav.terminal",
            },
            EventKind::Frame(FrameEvent::Accepted { .. }) => "frame.accepted",
            EventKind::Frame(FrameEvent::Coalesced { .. }) => "frame.coalesced",
            EventKind::Frame(FrameEvent::Presented { .. }) => "frame.presented",
            EventKind::Frame(FrameEvent::Rejected { .. }) => "frame.rejected",
            EventKind::Frame(FrameEvent::Released { .. }) => "frame.released",
            EventKind::Frame(FrameEvent::Retired { .. }) => "frame.retired",
            EventKind::Surface(_) => "surface",
            EventKind::Input(InputRecord::Shortcut { .. }) => "input.shortcut",
            EventKind::Input(InputRecord::Rejected { .. }) => "input.rejected",
            EventKind::Input(_) => "input",
            EventKind::Prompt(PromptEvent::Requested { .. }) => "prompt.requested",
            EventKind::Prompt(_) => "prompt.answered",
            EventKind::Download(DownloadEvent::Requested { .. }) => "download.requested",
            EventKind::Download(_) => "download.decided",
            EventKind::View(ViewEvent::Created { .. }) => "view.created",
            EventKind::View(ViewEvent::Destroyed { .. }) => "view.destroyed",
            EventKind::View(ViewEvent::RenderLost { .. }) => "view.renderer_lost",
            EventKind::View(ViewEvent::Recovered { .. }) => "view.recovered",
            EventKind::View(_) => "view.renderer",
            EventKind::Command(_) => "command.terminal",
            EventKind::Page(PageEvent::Evaluated { .. }) => "page.evaluated",
            EventKind::Page(PageEvent::LocationRequested { .. }) => "page.location",
            EventKind::Page(PageEvent::DeadlineExited { .. }) => "page.deadline",
            EventKind::Diagnostic(DiagnosticEvent::Rejected { .. }) => "diag.rejected",
            EventKind::Diagnostic(DiagnosticEvent::Dropped { .. }) => "diag.dropped",
        }
    }
}

/// Converts an API error into a diagnostic event payload label.
#[must_use]
pub fn error_label(error: &HostError) -> String {
    error.label().to_owned()
}

/// Navigation generation alias used by delegate records.
pub type NavGeneration = NavigationGeneration;
