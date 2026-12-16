#![forbid(unsafe_code)]

//! Tile grid, scroll/pinch transform, animation clock, and frame schedule.
//!
//! Spec: Aux Engine SPEC §13 (tiling, off-main-thread scroll and pinch-zoom,
//! compositor animations, display-locked frame scheduling).
//!
//! The schedule can target 120 Hz and counts missed deadlines. It does not
//! report a display dropped-frame rate. `CALayer` and `IOSurface` presentation
//! are absent. [`present_one_frame`] submits one offscreen frame through the
//! existing `ae-gpu` Metal render path.

mod clock;
mod error;
mod layer;
mod pacer;
mod present;
mod schedule;
mod tile;
mod transform;

pub use clock::{AnimationClock, ScalarAnimation};
pub use error::CompositorError;
pub use layer::{
    AnimatedProperty, CompletedLayerAnimation, CompositeOutput, DEFAULT_LAYER_MEMORY_BUDGET,
    LayerAnimation, LayerClip, LayerEligibility, LayerFallbackReason, LayerId, LayerProps,
    LayerSurface, LayerTree, RetainedLayer,
};
pub use pacer::{
    DamageKind, FrameDecision, FramePacer, MAX_IN_FLIGHT_FRAMES, MotionPreference, PacerStats,
    PresentationVisibility,
};
pub use present::{FRAME_CENTER_RGBA, PresentedFrame, pixel_offset, present_one_frame};
pub use schedule::{FrameSchedule, FrameTicket};
pub use tile::{ContentRect, ScrollVelocity, TILE_EDGE_PX, TileCoord, TileGrid};
pub use transform::ScrollPinch;

/// Largest content or viewport edge, in CSS pixels.
///
/// Every integer in this range is exactly representable as `f32`, so scroll
/// and pinch math does not round pixel indexes.
pub const MAX_CONTENT_EXTENT: u32 = 1 << 20;
