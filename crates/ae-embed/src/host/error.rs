//! Host-facing failure taxonomy.
//!
//! Every rejection is a value, never a panic: a host that mangles a handle, a
//! frame, or an input event gets a typed error back and the view keeps running.
//!
//! Spec: Aux Engine SPEC §21; Moonshot 03 contract table rows "Engine →
//! Partition → View", "Command → Event", "Surface binding", "Frame delivery",
//! "Input and delegates".

use super::ids::{CommandId, FrameId, SurfaceGeneration, ViewHandle};

/// Why a host call was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// A handle's generation no longer matches the live slot.
    ///
    /// Raised after view replacement, destruction, partition destruction, and
    /// renderer restart. The payload names both generations.
    StaleHandle {
        /// Generation the caller used.
        used: u32,
        /// Generation that is live now (or the last one, if the slot is gone).
        live: u32,
    },
    /// The addressed slot was destroyed and not recreated.
    Revoked {
        /// Handle the caller used.
        view: ViewHandle,
    },
    /// The command ID is unknown to this host.
    UnknownCommand {
        /// Command the caller completed.
        command: CommandId,
    },
    /// The command already reached its single terminal outcome.
    AlreadySettled {
        /// Command that was completed twice.
        command: CommandId,
    },
    /// A navigation or evaluation was attempted while the document is owned by
    /// a renderer process.
    OwnedByRenderer {
        /// Renderer process ID that owns the document.
        pid: u32,
    },
    /// A renderer owns the document but has exited; recover the view first.
    RendererLost {
        /// Renderer process that exited.
        pid: u32,
    },
    /// The view is healthy, so it cannot be recovered.
    NotLost,
    /// `back` was called with no earlier history entry.
    NoBackEntry,
    /// `forward` was called with no later history entry.
    NoForwardEntry,
    /// `reload` was called with no stored document to reload.
    NoReloadEntry,
    /// The document is already mutably owned by another view.
    DocumentOwnedElsewhere {
        /// View that currently owns the document.
        owner: ViewHandle,
    },
    /// A frame was rejected by validation.
    Frame(FrameReject),
    /// A surface binding request was rejected.
    Surface(SurfaceReject),
    /// An input event was rejected.
    Input(InputReject),
    /// The host API was called from a thread other than the creating thread.
    WrongThread,
    /// The host has been shut down.
    Shutdown,
    /// The engine reported a failure (message is already redacted).
    Engine(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleHandle { used, live } => {
                write!(formatter, "stale handle: generation {used}, live {live}")
            }
            Self::Revoked { view } => write!(formatter, "view {view:?} was revoked"),
            Self::UnknownCommand { command } => {
                write!(formatter, "unknown command {}", command.raw())
            }
            Self::AlreadySettled { command } => {
                write!(formatter, "command {} already settled", command.raw())
            }
            Self::OwnedByRenderer { pid } => {
                write!(formatter, "document is owned by renderer {pid}")
            }
            Self::RendererLost { pid } => {
                write!(formatter, "renderer {pid} exited; recover the view")
            }
            Self::NotLost => formatter.write_str("view is not in a loss state"),
            Self::NoBackEntry => formatter.write_str("no earlier history entry"),
            Self::NoForwardEntry => formatter.write_str("no later history entry"),
            Self::NoReloadEntry => formatter.write_str("no stored document to reload"),
            Self::DocumentOwnedElsewhere { owner } => {
                write!(formatter, "document is owned by view {owner:?}")
            }
            Self::Frame(reject) => write!(formatter, "frame rejected: {reject}"),
            Self::Surface(reject) => write!(formatter, "surface rejected: {reject}"),
            Self::Input(reject) => write!(formatter, "input rejected: {reject}"),
            Self::WrongThread => formatter.write_str("host called from a non-owner thread"),
            Self::Shutdown => formatter.write_str("host is shut down"),
            Self::Engine(message) => write!(formatter, "engine: {message}"),
        }
    }
}

impl std::error::Error for HostError {}

/// Why a submitted frame was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameReject {
    /// Width or height is zero.
    EmptyExtent,
    /// The frame is wider or taller than the bound surface.
    OutsideSurface {
        /// Frame width.
        width: u32,
        /// Frame height.
        height: u32,
        /// Surface pixel width.
        surface_width: u32,
        /// Surface pixel height.
        surface_height: u32,
    },
    /// `stride` is smaller than `width * bytes_per_pixel`.
    ShortStride {
        /// Supplied stride in bytes.
        stride: usize,
        /// Minimum legal stride.
        minimum: usize,
    },
    /// The byte slice length is not `stride * height`.
    LengthMismatch {
        /// Supplied length.
        length: usize,
        /// Required length.
        required: usize,
    },
    /// A damage rectangle leaves `0..width × 0..height`.
    BadDamage {
        /// Damaged rectangle index.
        index: usize,
    },
    /// The frame carried no damage, so it cannot be presented incrementally.
    EmptyDamage,
    /// The pixel format cannot represent the surface colour space.
    FormatMismatch {
        /// Surface colour space label.
        colour_space: &'static str,
    },
    /// The frame names a document the view has not committed.
    StaleDocument {
        /// Document the frame was produced for.
        document: u64,
        /// Document that is committed now, if any.
        committed: Option<u64>,
    },
    /// The frame names a surface generation that is no longer bound.
    StaleSurface {
        /// Surface generation the frame was produced for.
        used: SurfaceGeneration,
        /// Surface generation bound now, if any.
        live: Option<SurfaceGeneration>,
    },
    /// Frame sequence numbers went backwards for this surface generation.
    OutOfOrder {
        /// Newest accepted sequence number.
        newest: u64,
        /// Sequence number supplied.
        supplied: u64,
    },
    /// The in-flight bound is reached and the frame cannot be coalesced.
    InFlightLimit {
        /// Configured in-flight bound.
        limit: u8,
    },
    /// The renderer that produced the document has exited.
    RendererLost {
        /// Renderer process that exited.
        pid: u32,
    },
    /// The surface is suspended or detached, so it cannot accept frames.
    SurfaceInactive {
        /// Current surface state label.
        state: &'static str,
    },
    /// Swapchain buffer slot index lies outside the configured `3..=4` ring.
    InvalidSlot {
        /// Supplied slot index.
        slot: u8,
        /// Configured swapchain buffer count.
        count: u8,
    },
    /// Swapchain buffer slot is already acquired and has not been released yet.
    SlotBusy {
        /// Busy slot index.
        slot: u8,
    },
    /// Timeline fence value did not advance monotonically.
    InvalidFence {
        /// Previous highest signaled value.
        previous: u64,
        /// Supplied value.
        supplied: u64,
    },
    /// A [`FrameLease`](super::FrameLease) was passed to `release_frame` more than once.
    DoubleRelease {
        /// Frame whose lease was released twice.
        id: FrameId,
    },
}

impl std::fmt::Display for FrameReject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyExtent => formatter.write_str("empty extent"),
            Self::OutsideSurface {
                width,
                height,
                surface_width,
                surface_height,
            } => write!(
                formatter,
                "{width}x{height} outside {surface_width}x{surface_height}"
            ),
            Self::ShortStride { stride, minimum } => {
                write!(formatter, "stride {stride} under minimum {minimum}")
            }
            Self::LengthMismatch { length, required } => {
                write!(formatter, "length {length} != required {required}")
            }
            Self::BadDamage { index } => write!(formatter, "damage {index} outside the frame"),
            Self::EmptyDamage => formatter.write_str("no damage rectangle"),
            Self::FormatMismatch { colour_space } => {
                write!(formatter, "format cannot represent {colour_space}")
            }
            Self::StaleDocument {
                document,
                committed,
            } => write!(
                formatter,
                "document {document} is not committed ({committed:?})"
            ),
            Self::StaleSurface { used, live } => {
                write!(
                    formatter,
                    "surface generation {} superseded by {live:?}",
                    used.raw()
                )
            }
            Self::OutOfOrder { newest, supplied } => {
                write!(formatter, "sequence {supplied} not after {newest}")
            }
            Self::InFlightLimit { limit } => write!(formatter, "in-flight bound {limit} reached"),
            Self::SurfaceInactive { state } => write!(formatter, "surface {state}"),
            Self::RendererLost { pid } => write!(formatter, "renderer {pid} exited"),
            Self::InvalidSlot { slot, count } => {
                write!(formatter, "swapchain slot {slot} outside 0..{count}")
            }
            Self::SlotBusy { slot } => write!(formatter, "swapchain slot {slot} still in use"),
            Self::InvalidFence { previous, supplied } => {
                write!(
                    formatter,
                    "timeline fence {supplied} did not advance past {previous}"
                )
            }
            Self::DoubleRelease { id } => {
                write!(formatter, "frame {} lease released twice", id.raw())
            }
        }
    }
}

impl std::error::Error for FrameReject {}

impl FrameReject {
    /// Whether the frame lost a race rather than being malformed.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        matches!(
            self,
            Self::StaleDocument { .. } | Self::StaleSurface { .. } | Self::OutOfOrder { .. }
        )
    }

    /// Whether the producer must wait for a new document or surface binding.
    #[must_use]
    pub const fn needs_rebind(&self) -> bool {
        matches!(
            self,
            Self::StaleSurface { .. } | Self::SurfaceInactive { .. } | Self::RendererLost { .. }
        )
    }
}

/// Why a surface binding request was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceReject {
    /// Device scale is not finite and positive.
    BadScale,
    /// Viewport or pixel extent is empty.
    EmptyExtent,
    /// Pixel extent does not match `viewport × device_scale` (rounded up).
    ScaleMismatch {
        /// Required pixel extent `(width, height)`.
        expected: (u32, u32),
        /// Supplied pixel extent.
        supplied: (u32, u32),
    },
    /// The surface is already bound; reattach is required first.
    AlreadyBound,
    /// The surface is not bound at all.
    NotBound,
    /// The surface is suspended or detached.
    Inactive {
        /// Current state label.
        state: &'static str,
    },
    /// The view was destroyed.
    Revoked,
    /// Swapchain buffer count must be 3 or 4 per view (contract 3).
    InvalidSwapchainCount {
        /// Supplied buffer count.
        supplied: u8,
    },
}

impl std::fmt::Display for SurfaceReject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadScale => formatter.write_str("device scale must be finite and positive"),
            Self::EmptyExtent => formatter.write_str("empty extent"),
            Self::ScaleMismatch { expected, supplied } => write!(
                formatter,
                "extent {supplied:?} does not match viewport x scale {expected:?}"
            ),
            Self::AlreadyBound => formatter.write_str("surface already bound"),
            Self::NotBound => formatter.write_str("surface not bound"),
            Self::Inactive { state } => write!(formatter, "surface {state}"),
            Self::Revoked => formatter.write_str("view revoked"),
            Self::InvalidSwapchainCount { supplied } => {
                write!(formatter, "swapchain buffer count {supplied} not in 3..=4")
            }
        }
    }
}

impl std::error::Error for SurfaceReject {}

/// Why an input event was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputReject {
    /// Pointer moves/ups arrived with no capture and no hover target.
    NoTarget,
    /// Another owner holds pointer capture.
    CaptureHeld {
        /// Owning view.
        owner: ViewHandle,
    },
    /// The event names a document the view has not committed.
    StaleDocument {
        /// Document the input was produced for.
        document: u64,
        /// Document that is committed now, if any.
        committed: Option<u64>,
    },
    /// The event names a surface generation that is no longer bound.
    StaleSurface {
        /// Surface generation used.
        used: SurfaceGeneration,
    },
    /// The surface is not visible, so the event cannot be trusted for activation.
    SurfaceHidden,
    /// The view is not focused.
    NotFocused,
    /// No IME composition is active.
    NoComposition,
    /// No focus target is set.
    NoFocus,
    /// The focus target is not editable.
    NotEditable,
    /// The document had no transient user activation left.
    NoActivation,
}

impl std::fmt::Display for InputReject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTarget => formatter.write_str("no target for pointer event"),
            Self::CaptureHeld { owner } => write!(formatter, "capture held by {owner:?}"),
            Self::StaleDocument {
                document,
                committed,
            } => write!(
                formatter,
                "document {document} is not committed ({committed:?})"
            ),
            Self::StaleSurface { used } => {
                write!(formatter, "surface generation {} not bound", used.raw())
            }
            Self::SurfaceHidden => formatter.write_str("surface hidden"),
            Self::NotFocused => formatter.write_str("view not focused"),
            Self::NoComposition => formatter.write_str("no composition"),
            Self::NoFocus => formatter.write_str("no focus target"),
            Self::NotEditable => formatter.write_str("focus target not editable"),
            Self::NoActivation => formatter.write_str("no transient user activation"),
        }
    }
}

impl std::error::Error for InputReject {}

impl HostError {
    /// Whether the handle named by this error is no longer the live one.
    ///
    /// A caller that sees this must stop using the handle it holds.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        matches!(
            self,
            Self::StaleHandle { .. } | Self::Revoked { .. } | Self::AlreadySettled { .. }
        )
    }

    /// Alias of [`HostError::is_revoked`]; kept for callers written before the
    /// dedicated predicates existed.
    #[must_use]
    pub const fn is_revocation(&self) -> bool {
        self.is_revoked()
    }

    /// Whether the rejection is a staleness rule rather than a bad argument.
    ///
    /// Stale work is expected during recovery (a frame or navigation that lost a
    /// race) and should not be reported to the user as an error.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        match self {
            Self::StaleHandle { .. } | Self::AlreadySettled { .. } => true,
            Self::Frame(reject) => reject.is_stale(),
            Self::Surface(_)
            | Self::Input(_)
            | Self::UnknownCommand { .. }
            | Self::OwnedByRenderer { .. }
            | Self::RendererLost { .. }
            | Self::NotLost
            | Self::NoBackEntry
            | Self::NoForwardEntry
            | Self::NoReloadEntry
            | Self::DocumentOwnedElsewhere { .. }
            | Self::Revoked { .. }
            | Self::WrongThread
            | Self::Shutdown
            | Self::Engine(_) => false,
        }
    }

    /// Whether this error means the view needs [`Host::recover_view`](crate::host::Host::recover_view).
    #[must_use]
    pub const fn needs_recovery(&self) -> bool {
        matches!(self, Self::RendererLost { .. })
    }

    /// Whether a typed history rejection came back.
    #[must_use]
    pub const fn is_history_exhausted(&self) -> bool {
        matches!(
            self,
            Self::NoBackEntry | Self::NoForwardEntry | Self::NoReloadEntry
        )
    }

    /// Whether this error is a frame validation failure.
    #[must_use]
    pub const fn is_frame_reject(&self) -> bool {
        matches!(self, Self::Frame(_))
    }

    /// Short machine-readable label for diagnostics counters.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::StaleHandle { .. } | Self::Revoked { .. } => "revoked",
            Self::AlreadySettled { .. } => "already_settled",
            Self::UnknownCommand { .. } => "unknown_command",
            Self::OwnedByRenderer { .. } => "owned_by_renderer",
            Self::RendererLost { .. } => "renderer_lost",
            Self::NotLost => "not_lost",
            Self::NoBackEntry => "no_back_entry",
            Self::NoForwardEntry => "no_forward_entry",
            Self::NoReloadEntry => "no_reload_entry",
            Self::DocumentOwnedElsewhere { .. } => "document_owned_elsewhere",
            Self::Frame(_) => "frame_reject",
            Self::Surface(_) => "surface_reject",
            Self::Input(_) => "input_reject",
            Self::WrongThread => "wrong_thread",
            Self::Shutdown => "shutdown",
            Self::Engine(_) => "engine",
        }
    }
}

/// Frames a document or frame identifier for diagnostics without leaking a
/// payload. Kept here so callers do not re-implement it.
#[must_use]
pub fn frame_label(frame: FrameId) -> String {
    format!("f{}", frame.raw())
}
