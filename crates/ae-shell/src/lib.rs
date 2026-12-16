#![forbid(unsafe_code)]

//! Standalone headed reference browser library surface (`ae-shell`).
//!
//! Pairs [`ae_embed::sdk`] (`Engine`, `StoragePartition`, `WebView`,
//! `HostSurface`, `ViewDelegate`) with [`ae_kernel`] (`IsolatedSession`,
//! `FrameTree`, `SessionHistory`, `PartitionRegistry`), [`ae_compositor`]
//! (`FrameSchedule`, `TileGrid`, Metal offscreen presentation), [`ae_a11y`]
//! (OOPIF-stitched accessibility tree with layout bounds), and [`ae_dom`]
//! (focus, form input, `contenteditable`, selection, and clipboard) so the
//! same interactive browser journey replays deterministically across macOS,
//! Linux Wayland, and headless targets.

pub mod chrome_icons;
pub mod clipboard;
pub mod cpu_trace;
pub mod interactive;
pub mod trace;
pub mod viewport_renderer;
pub mod window_chrome;

pub use interactive::{
    A11yBounds, A11yLandmarkSummary, CaretMove, ClickNavigation, ClickOutcome,
    ClipboardCopyOutcome, CrashRecoveryReceipt, DomHit, FrameRenderReceipt, HitTargetSummary,
    HoverOutcome, InteractionDigest, InteractionError, InteractionStep, InteractionTelemetry,
    InteractionTrace, InteractiveBrowser, IsolationVerdicts, MemorySnapshot,
    PartitionIsolationReceipt, PointerDownOutcome, ProcessLauncher, SelectionOutcome,
    StitchedA11yNode, TickOutcome, locate_renderer_binary, printable_key_text,
    replay_canonical_journey,
};
pub use viewport_renderer::{FrameRenderStats, ViewportRenderer};
