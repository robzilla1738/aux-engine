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
    /// The surface is suspended or detached, so it cannot accept frames.
    SurfaceInactive {
        /// Current surface state label.
        state: &'static str,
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
        }
    }
}

impl std::error::Error for FrameReject {}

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
    /// Whether this error means the caller must re-resolve its handle.
    #[must_use]
    pub const fn is_revocation(&self) -> bool {
        matches!(self, Self::StaleHandle { .. } | Self::Revoked { .. })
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
            Self::UnknownCommand { .. } => "unknown_command",
            Self::AlreadySettled { .. } => "already_settled",
            Self::OwnedByRenderer { .. } => "owned_by_renderer",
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
