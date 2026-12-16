//! Retained compositor layer tree, fast-path eligibility, hit testing, and CPU
//! layer composition fallback.
//!
//! Spec: Aux Engine SPEC §13 (retained layers/tiles for transform, opacity, and
//! scroll composition; preserved hit-testing and clipping; honest fallback when
//! effects require full rasterization).

use std::collections::HashMap;
use std::sync::Arc;

use crate::MAX_CONTENT_EXTENT;
use crate::clock::{AnimationClock, ScalarAnimation};
use crate::error::{CompositorError, validation};
use crate::pacer::MotionPreference;
use crate::transform::ScrollPinch;

/// Default bounded byte budget for retained layer surfaces (`64 MiB`).
pub const DEFAULT_LAYER_MEMORY_BUDGET: usize = 64 * 1024 * 1024;

/// Maximum pixel count for a single retained layer surface (`16M` pixels = `64 MiB`).
const MAX_LAYER_PIXELS: usize = 16 * 1024 * 1024;

/// Stable identifier for a retained compositor layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayerId(pub u64);

/// Axis-aligned integer clip rectangle in viewport pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerClip {
    /// Left edge in viewport pixels.
    pub x: i32,
    /// Top edge in viewport pixels.
    pub y: i32,
    /// Width in viewport pixels.
    pub width: u32,
    /// Height in viewport pixels.
    pub height: u32,
}

impl LayerClip {
    /// Intersects `self` with `[0, viewport_w) x [0, viewport_h)`.
    #[must_use]
    pub fn clamp_to_viewport(
        self,
        viewport_w: u32,
        viewport_h: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        let vw = i64::from(viewport_w);
        let vh = i64::from(viewport_h);
        let x0 = i64::from(self.x).max(0).min(vw);
        let y0 = i64::from(self.y).max(0).min(vh);
        let x1 = (i64::from(self.x) + i64::from(self.width)).max(0).min(vw);
        let y1 = (i64::from(self.y) + i64::from(self.height)).max(0).min(vh);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some((
            u32::try_from(x0).ok()?,
            u32::try_from(y0).ok()?,
            u32::try_from(x1).ok()?,
            u32::try_from(y1).ok()?,
        ))
    }
}

/// Retained `Rgba8Unorm` bitmap backing a compositor layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerSurface {
    width: u32,
    height: u32,
    pixels: Arc<[u8]>,
    content_revision: u64,
}

impl LayerSurface {
    /// Validates and constructs a tightly packed `Rgba8Unorm` layer surface.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if dimensions are empty/oversized
    /// or `pixels.len() != width * height * 4`.
    pub fn new(
        width: u32,
        height: u32,
        pixels: Arc<[u8]>,
        content_revision: u64,
    ) -> Result<Self, CompositorError> {
        if width == 0 || height == 0 || width > MAX_CONTENT_EXTENT || height > MAX_CONTENT_EXTENT {
            return Err(validation(format!(
                "layer surface edges must be 1..={MAX_CONTENT_EXTENT}"
            )));
        }
        let px_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or_else(|| validation("layer pixel count overflow"))?;
        if px_count > MAX_LAYER_PIXELS {
            return Err(validation(format!(
                "layer surface exceeds {MAX_LAYER_PIXELS} pixels"
            )));
        }
        let expected_bytes = px_count
            .checked_mul(4)
            .ok_or_else(|| validation("layer byte length overflow"))?;
        if pixels.len() != expected_bytes {
            return Err(validation(format!(
                "layer pixel length {} does not match {expected_bytes}",
                pixels.len()
            )));
        }
        Ok(Self {
            width,
            height,
            pixels,
            content_revision,
        })
    }

    /// Surface width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Surface height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed `Rgba8Unorm` bytes.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Monotonic content revision used to detect unchanged surface uploads.
    #[must_use]
    pub const fn content_revision(&self) -> u64 {
        self.content_revision
    }

    /// Byte footprint of this layer's pixel buffer.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

/// Compositor-mutable properties of a retained layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerProps {
    /// Base X position in content space (or viewport space if `!scroll_coupled`).
    pub offset_x: f32,
    /// Base Y position in content space (or viewport space if `!scroll_coupled`).
    pub offset_y: f32,
    /// CSS transform horizontal translation in pixels.
    pub translate_x: f32,
    /// CSS transform vertical translation in pixels.
    pub translate_y: f32,
    /// Axis-aligned horizontal scale (`> 0`).
    pub scale_x: f32,
    /// Axis-aligned vertical scale (`> 0`).
    pub scale_y: f32,
    /// Layer opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Whether this layer scrolls with [`ScrollPinch`] (`false` for `position: fixed`).
    pub scroll_coupled: bool,
    /// Optional axis-aligned clip in viewport pixels.
    pub clip: Option<LayerClip>,
    /// Optional explicit reason this layer requires full CPU raster fallback
    /// (e.g. `backdrop-filter`, rounded/path clip, complex blend, or 3D/rotation).
    pub fallback_reason: Option<LayerFallbackReason>,
}

impl Default for LayerProps {
    fn default() -> Self {
        Self {
            offset_x: 0.0,
            offset_y: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            opacity: 1.0,
            scroll_coupled: true,
            clip: None,
            fallback_reason: None,
        }
    }
}

/// Honest reason why a frame cannot take the retained-layer compositor fast path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LayerFallbackReason {
    /// Viewport has zero width or height.
    ZeroSizedViewport,
    /// Layer tree contains no retained layers.
    EmptyLayerTree,
    /// A layer uses `backdrop-filter`.
    BackdropFilter,
    /// A layer uses a non-axis-aligned clip or mask.
    NonAxisClip,
    /// A layer uses a complex blend mode.
    ComplexBlendMode,
    /// A layer uses rotation, skew, 3D, non-positive scale, or non-finite values.
    UnsupportedTransform,
}

/// Fast-path eligibility result for a [`LayerTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerEligibility {
    /// Every layer can be composited directly from retained surfaces.
    Eligible,
    /// Full rasterization fallback is required for correctness.
    CpuFallback(LayerFallbackReason),
}

/// Property animated on the compositor thread without main-thread restyle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimatedProperty {
    /// Horizontal transform translation.
    TranslateX,
    /// Vertical transform translation.
    TranslateY,
    /// Layer opacity (`[0, 1]`).
    Opacity,
}

/// Compositor-driven scalar animation bound to a retained layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerAnimation {
    /// Target layer identifier.
    pub layer_id: LayerId,
    /// Property driven by `scalar`.
    pub property: AnimatedProperty,
    /// Linear animation timeline record.
    pub scalar: ScalarAnimation,
    /// Whether completion has already been reported.
    pub completed: bool,
}

/// Completed compositor animation notification so the main thread preserves
/// final CSS animation events (`animationend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletedLayerAnimation {
    /// Target layer identifier.
    pub layer_id: LayerId,
    /// Completed property.
    pub property: AnimatedProperty,
}

/// One retained layer entry inside a [`LayerTree`].
#[derive(Debug, Clone, PartialEq)]
pub struct RetainedLayer {
    /// Stable layer identifier.
    pub id: LayerId,
    /// Retained pixel surface.
    pub surface: LayerSurface,
    /// Current compositor properties.
    pub props: LayerProps,
}

/// Output of compositing a [`LayerTree`] into a viewport RGBA8 buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositeOutput {
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
    /// Tightly packed `Rgba8Unorm` pixels (row-major).
    pub pixels: Vec<u8>,
    /// Number of retained layers composited.
    pub layers_composited: usize,
    /// True when the scene signature matched the last present so neither
    /// pixel recomposition nor surface upload was needed.
    pub skipped_unchanged_upload: bool,
}

/// Retained layer tree supporting bounded memory eviction, compositor-driven
/// transform/opacity animations, exact hit-testing, and deterministic CPU
/// composition.
#[derive(Debug, Clone)]
pub struct LayerTree {
    layers: Vec<RetainedLayer>,
    animations: Vec<LayerAnimation>,
    max_bytes: usize,
    total_bytes: usize,
    last_signature: Option<u64>,
    last_frame: Option<Vec<u8>>,
    last_viewport: (u32, u32),
}

impl Default for LayerTree {
    fn default() -> Self {
        Self::new(DEFAULT_LAYER_MEMORY_BUDGET)
    }
}

impl LayerTree {
    /// Creates an empty layer tree with an explicit byte budget for retained
    /// layer surfaces.
    #[must_use]
    pub const fn new(max_bytes: usize) -> Self {
        Self {
            layers: Vec::new(),
            animations: Vec::new(),
            max_bytes,
            total_bytes: 0,
            last_signature: None,
            last_frame: None,
            last_viewport: (0, 0),
        }
    }

    /// Total retained pixel bytes across all layers in this tree.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Configured memory budget in bytes.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current back-to-front ordered layers.
    #[must_use]
    pub fn layers(&self) -> &[RetainedLayer] {
        &self.layers
    }

    /// Clears all retained layers, animations, and cached output (e.g. on navigation).
    pub fn clear(&mut self) {
        self.layers.clear();
        self.animations.clear();
        self.total_bytes = 0;
        self.last_signature = None;
        self.last_frame = None;
        self.last_viewport = (0, 0);
    }

    /// Inserts or replaces a retained layer while enforcing `max_bytes`.
    ///
    /// Replacing an existing layer preserves its paint order; inserting a new
    /// layer appends it on top. If adding the layer would exceed `max_bytes`,
    /// oldest non-matching layers are evicted from the front (or the insert is
    /// rejected if the single surface alone exceeds `max_bytes`).
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if the single surface exceeds
    /// `max_bytes` or properties contain non-finite values.
    pub fn upsert_layer(
        &mut self,
        id: LayerId,
        surface: LayerSurface,
        props: LayerProps,
    ) -> Result<(), CompositorError> {
        validate_props_finite(props)?;
        let new_bytes = surface.byte_len();
        if new_bytes > self.max_bytes {
            return Err(validation(format!(
                "layer surface ({new_bytes} bytes) exceeds layer tree budget ({} bytes)",
                self.max_bytes
            )));
        }
        if let Some(existing) = self.layers.iter_mut().find(|layer| layer.id == id) {
            self.total_bytes = self.total_bytes.saturating_sub(existing.surface.byte_len());
            existing.surface = surface;
            existing.props = props;
            self.total_bytes = self.total_bytes.saturating_add(new_bytes);
        } else {
            self.layers.push(RetainedLayer { id, surface, props });
            self.total_bytes = self.total_bytes.saturating_add(new_bytes);
        }
        self.enforce_memory_budget(Some(id));
        Ok(())
    }

    /// Updates only the compositor-owned properties (`translate`, `scale`,
    /// `opacity`, `clip`, etc.) of an existing retained layer without
    /// re-uploading its pixel surface.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if the layer does not exist or
    /// properties are non-finite.
    pub fn update_props(&mut self, id: LayerId, props: LayerProps) -> Result<(), CompositorError> {
        validate_props_finite(props)?;
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.id == id) else {
            return Err(validation("layer id not found in layer tree"));
        };
        layer.props = props;
        Ok(())
    }

    /// Removes any layer whose id is not in `keep_ids` and drops animations
    /// targeting removed layers.
    pub fn retain_layers(&mut self, keep_ids: &[LayerId]) {
        let mut retained = Vec::with_capacity(self.layers.len());
        let mut bytes = 0_usize;
        for layer in self.layers.drain(..) {
            if keep_ids.contains(&layer.id) {
                bytes = bytes.saturating_add(layer.surface.byte_len());
                retained.push(layer);
            }
        }
        self.layers = retained;
        self.total_bytes = bytes;
        self.animations
            .retain(|anim| keep_ids.contains(&anim.layer_id));
    }

    /// Registers a compositor-driven animation on `layer_id`.
    pub fn add_animation(&mut self, animation: LayerAnimation) {
        self.animations.retain(|existing| {
            !(existing.layer_id == animation.layer_id && existing.property == animation.property)
        });
        self.animations.push(animation);
    }

    /// Whether any registered compositor animation is still unfinished.
    #[must_use]
    pub fn has_active_animations(&self) -> bool {
        self.animations.iter().any(|anim| !anim.completed)
    }

    /// Earliest completion deadline among unfinished compositor animations,
    /// relative to `clock_origin_ns`.
    #[must_use]
    pub fn next_animation_end_ns(&self, clock_origin_ns: u64) -> Option<u64> {
        self.animations
            .iter()
            .filter(|anim| !anim.completed)
            .filter_map(|anim| {
                clock_origin_ns
                    .checked_add(anim.scalar.start_ns)?
                    .checked_add(anim.scalar.duration_ns)
            })
            .min()
    }

    /// Advances all compositor animations at `now_ns`, applying updated
    /// transform/opacity values directly onto retained layers.
    ///
    /// Under [`MotionPreference::Reduced`], animations snap directly to their
    /// target `to` value once started and emit completion records so final
    /// `animationend` semantics are preserved.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if `clock.sample` rejects `now_ns`.
    pub fn tick_animations(
        &mut self,
        clock: &AnimationClock,
        now_ns: u64,
        motion: MotionPreference,
    ) -> Result<Vec<CompletedLayerAnimation>, CompositorError> {
        let mut index_by_id: HashMap<LayerId, usize> = HashMap::with_capacity(self.layers.len());
        for (idx, layer) in self.layers.iter().enumerate() {
            index_by_id.insert(layer.id, idx);
        }
        let elapsed = clock
            .elapsed_ns(now_ns)
            .ok_or_else(|| validation("timestamp is before the animation clock origin"))?;
        let mut completed = Vec::new();
        for anim in &mut self.animations {
            if anim.completed {
                continue;
            }
            let Some(&layer_idx) = index_by_id.get(&anim.layer_id) else {
                anim.completed = true;
                continue;
            };
            let end_offset = anim.scalar.start_ns.saturating_add(anim.scalar.duration_ns);
            let (value, finished) = if motion == MotionPreference::Reduced {
                if elapsed >= anim.scalar.start_ns {
                    (anim.scalar.to, true)
                } else {
                    (anim.scalar.from, false)
                }
            } else {
                let sampled = clock.sample(now_ns, anim.scalar)?;
                (sampled, elapsed >= end_offset)
            };
            let props = &mut self.layers[layer_idx].props;
            match anim.property {
                AnimatedProperty::TranslateX => props.translate_x = value,
                AnimatedProperty::TranslateY => props.translate_y = value,
                AnimatedProperty::Opacity => props.opacity = value.clamp(0.0, 1.0),
            }
            if finished {
                anim.completed = true;
                completed.push(CompletedLayerAnimation {
                    layer_id: anim.layer_id,
                    property: anim.property,
                });
            }
        }
        Ok(completed)
    }

    /// Evaluates whether the entire layer tree can be composited via the
    /// retained-layer fast path without falling back to full rasterization.
    #[must_use]
    pub fn check_fast_path(&self, viewport_width: u32, viewport_height: u32) -> LayerEligibility {
        if viewport_width == 0 || viewport_height == 0 {
            return LayerEligibility::CpuFallback(LayerFallbackReason::ZeroSizedViewport);
        }
        if self.layers.is_empty() {
            return LayerEligibility::CpuFallback(LayerFallbackReason::EmptyLayerTree);
        }
        for layer in &self.layers {
            let p = layer.props;
            if let Some(reason) = p.fallback_reason {
                return LayerEligibility::CpuFallback(reason);
            }
            if !p.scale_x.is_finite()
                || !p.scale_y.is_finite()
                || p.scale_x <= 0.0
                || p.scale_y <= 0.0
                || !p.opacity.is_finite()
            {
                return LayerEligibility::CpuFallback(LayerFallbackReason::UnsupportedTransform);
            }
        }
        LayerEligibility::Eligible
    }

    /// Hit-tests `(viewport_x, viewport_y)` front-to-back across retained
    /// layers, applying each layer's clip, scroll/pinch coupling, offset,
    /// translation, and scale.
    ///
    /// Returns `Some((layer_id, local_x, local_y))` for the topmost matching
    /// layer. Spec: CSS Color 4 §3.2 (`opacity: 0` layers remain hit-testable).
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if coordinates are non-finite.
    pub fn hit_test(
        &self,
        viewport_x: f32,
        viewport_y: f32,
        scroll: &ScrollPinch,
    ) -> Result<Option<(LayerId, f32, f32)>, CompositorError> {
        if !viewport_x.is_finite() || !viewport_y.is_finite() {
            return Err(validation("hit-test coordinates must be finite"));
        }
        for layer in self.layers.iter().rev() {
            let p = layer.props;
            if let Some(clip) = p.clip {
                let vx = f64::from(viewport_x);
                let vy = f64::from(viewport_y);
                let left = f64::from(clip.x);
                let top = f64::from(clip.y);
                let right = left + f64::from(clip.width);
                let bottom = top + f64::from(clip.height);
                if vx < left || vx >= right || vy < top || vy >= bottom {
                    continue;
                }
            }
            if p.scale_x <= 0.0 || p.scale_y <= 0.0 {
                continue;
            }
            let (base_x, base_y) = if p.scroll_coupled {
                scroll.viewport_to_content(viewport_x, viewport_y)?
            } else {
                (viewport_x, viewport_y)
            };
            let local_x = (base_x - p.offset_x - p.translate_x) / p.scale_x;
            let local_y = (base_y - p.offset_y - p.translate_y) / p.scale_y;
            let w = extent_to_f32(layer.surface.width());
            let h = extent_to_f32(layer.surface.height());
            if local_x >= 0.0 && local_x < w && local_y >= 0.0 && local_y < h {
                return Ok(Some((layer.id, local_x, local_y)));
            }
        }
        Ok(None)
    }

    /// Deterministic CPU compositor for retained layers.
    ///
    /// If the scene signature matches the previous composition at the same
    /// viewport size, returns the cached buffer with
    /// `skipped_unchanged_upload = true` so callers avoid redundant GPU/surface
    /// uploads.
    ///
    /// # Errors
    /// Returns [`CompositorError::Validation`] if the viewport is invalid or
    /// any layer is ineligible for fast-path composition.
    pub fn composite_cpu(
        &mut self,
        viewport_width: u32,
        viewport_height: u32,
        clear_rgba: [u8; 4],
        scroll: &ScrollPinch,
    ) -> Result<CompositeOutput, CompositorError> {
        if let LayerEligibility::CpuFallback(reason) =
            self.check_fast_path(viewport_width, viewport_height)
        {
            return Err(validation(format!(
                "layer tree requires CPU raster fallback: {reason:?}"
            )));
        }
        let signature = self.scene_signature(viewport_width, viewport_height, clear_rgba, scroll);
        if self.last_signature == Some(signature)
            && self.last_viewport == (viewport_width, viewport_height)
            && let Some(cached) = &self.last_frame
        {
            return Ok(CompositeOutput {
                width: viewport_width,
                height: viewport_height,
                pixels: cached.clone(),
                layers_composited: 0,
                skipped_unchanged_upload: true,
            });
        }

        let px_count = usize::try_from(viewport_width)
            .ok()
            .and_then(|w| {
                usize::try_from(viewport_height)
                    .ok()
                    .and_then(|h| w.checked_mul(h))
            })
            .ok_or_else(|| validation("viewport pixel count overflow"))?;
        if px_count > MAX_LAYER_PIXELS {
            return Err(validation(
                "viewport exceeds maximum compositor pixel count",
            ));
        }
        let byte_len = px_count
            .checked_mul(4)
            .ok_or_else(|| validation("viewport byte length overflow"))?;
        let mut pixels = vec![0_u8; byte_len];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            *chunk = clear_rgba;
        }

        for layer in &self.layers {
            composite_layer_into(&mut pixels, viewport_width, viewport_height, layer, scroll);
        }

        self.last_signature = Some(signature);
        self.last_viewport = (viewport_width, viewport_height);
        self.last_frame = Some(pixels.clone());
        Ok(CompositeOutput {
            width: viewport_width,
            height: viewport_height,
            pixels,
            layers_composited: self.layers.len(),
            skipped_unchanged_upload: false,
        })
    }

    fn enforce_memory_budget(&mut self, protect: Option<LayerId>) {
        while self.total_bytes > self.max_bytes {
            let Some(pos) = self
                .layers
                .iter()
                .position(|layer| Some(layer.id) != protect)
            else {
                break;
            };
            let removed = self.layers.remove(pos);
            self.total_bytes = self.total_bytes.saturating_sub(removed.surface.byte_len());
            self.animations.retain(|anim| anim.layer_id != removed.id);
        }
    }

    fn scene_signature(
        &self,
        viewport_width: u32,
        viewport_height: u32,
        clear_rgba: [u8; 4],
        scroll: &ScrollPinch,
    ) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        };
        mix(u64::from(viewport_width));
        mix(u64::from(viewport_height));
        mix(u64::from(u32::from_le_bytes(clear_rgba)));
        let (sx, sy) = scroll.scroll();
        mix(u64::from(canonical_f32(sx)));
        mix(u64::from(canonical_f32(sy)));
        mix(u64::from(canonical_f32(scroll.scale())));
        for layer in &self.layers {
            mix(layer.id.0);
            mix(layer.surface.content_revision());
            mix(u64::from(layer.surface.width()));
            mix(u64::from(layer.surface.height()));
            let p = layer.props;
            mix(u64::from(canonical_f32(p.offset_x)));
            mix(u64::from(canonical_f32(p.offset_y)));
            mix(u64::from(canonical_f32(p.translate_x)));
            mix(u64::from(canonical_f32(p.translate_y)));
            mix(u64::from(canonical_f32(p.scale_x)));
            mix(u64::from(canonical_f32(p.scale_y)));
            mix(u64::from(canonical_f32(p.opacity)));
            mix(u64::from(p.scroll_coupled));
            if let Some(c) = p.clip {
                mix(1);
                mix(u64::from(c.x.cast_unsigned()));
                mix(u64::from(c.y.cast_unsigned()));
                mix(u64::from(c.width));
                mix(u64::from(c.height));
            } else {
                mix(0);
            }
        }
        h
    }
}

fn composite_layer_into(
    dst: &mut [u8],
    viewport_width: u32,
    viewport_height: u32,
    layer: &RetainedLayer,
    scroll: &ScrollPinch,
) {
    let p = layer.props;
    let opacity = p.opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let (clip_left, clip_top, clip_right, clip_bottom) = match p.clip {
        Some(clip) => {
            let Some(rect) = clip.clamp_to_viewport(viewport_width, viewport_height) else {
                return;
            };
            rect
        }
        None => (0, 0, viewport_width, viewport_height),
    };

    let (scroll_x, scroll_y) = if p.scroll_coupled {
        scroll.scroll()
    } else {
        (0.0, 0.0)
    };
    let view_scale = if p.scroll_coupled {
        scroll.scale()
    } else {
        1.0
    };
    let origin_x = (p.offset_x + p.translate_x - scroll_x) * view_scale;
    let origin_y = (p.offset_y + p.translate_y - scroll_y) * view_scale;
    let total_scale_x = p.scale_x * view_scale;
    let total_scale_y = p.scale_y * view_scale;
    if total_scale_x <= 0.0 || total_scale_y <= 0.0 {
        return;
    }

    let layer_w = extent_to_f32(layer.surface.width());
    let layer_h = extent_to_f32(layer.surface.height());
    let min_x = floor_clamp_u32(origin_x, clip_left, clip_right);
    let min_y = floor_clamp_u32(origin_y, clip_top, clip_bottom);
    let max_x = ceil_clamp_u32(origin_x + layer_w * total_scale_x, clip_left, clip_right);
    let max_y = ceil_clamp_u32(origin_y + layer_h * total_scale_y, clip_top, clip_bottom);
    if max_x <= min_x || max_y <= min_y {
        return;
    }

    let src_pixels = layer.surface.pixels();
    let src_w = layer.surface.width();
    let src_h = layer.surface.height();
    let stride = viewport_width as usize;

    for vy in min_y..max_y {
        let local_y = (extent_to_f32(vy) + 0.5 - origin_y) / total_scale_y;
        if local_y < 0.0 || local_y >= layer_h {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let sy = (local_y.floor() as u32).min(src_h - 1);
        let src_row = (sy as usize) * (src_w as usize) * 4;
        let dst_row = (vy as usize) * stride * 4;
        for vx in min_x..max_x {
            let local_x = (extent_to_f32(vx) + 0.5 - origin_x) / total_scale_x;
            if local_x < 0.0 || local_x >= layer_w {
                continue;
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let sx = (local_x.floor() as u32).min(src_w - 1);
            let s_idx = src_row + (sx as usize) * 4;
            let d_idx = dst_row + (vx as usize) * 4;
            let src_px = [
                src_pixels[s_idx],
                src_pixels[s_idx + 1],
                src_pixels[s_idx + 2],
                src_pixels[s_idx + 3],
            ];
            let blended = blend_straight_rgba8(
                src_px,
                opacity,
                [dst[d_idx], dst[d_idx + 1], dst[d_idx + 2], dst[d_idx + 3]],
            );
            dst[d_idx..d_idx + 4].copy_from_slice(&blended);
        }
    }
}

/// Straight-alpha Porter-Duff `source-over` in gamma-encoded sRGB8 matching
/// CSS Compositing and Blending Level 1 §5.1.
#[allow(clippy::float_cmp)]
fn blend_straight_rgba8(src: [u8; 4], opacity: f32, dst: [u8; 4]) -> [u8; 4] {
    if src[3] == 0 {
        return dst;
    }
    if src[3] == 255 && opacity == 1.0 {
        return src;
    }
    let sa = (f32::from(src[3]) / 255.0) * opacity;
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let mix = |s: u8, d: u8| -> u8 {
        let sf = f32::from(s) / 255.0;
        let df = f32::from(d) / 255.0;
        let out = (sf * sa + df * da * (1.0 - sa)) / out_a;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let byte = (out.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
        byte
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let out_a_u8 = (out_a.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
    [
        mix(src[0], dst[0]),
        mix(src[1], dst[1]),
        mix(src[2], dst[2]),
        out_a_u8,
    ]
}

fn validate_props_finite(p: LayerProps) -> Result<(), CompositorError> {
    if ![
        p.offset_x,
        p.offset_y,
        p.translate_x,
        p.translate_y,
        p.scale_x,
        p.scale_y,
        p.opacity,
    ]
    .iter()
    .all(|v| v.is_finite())
    {
        return Err(validation("layer properties must be finite"));
    }
    Ok(())
}

fn canonical_f32(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

#[allow(clippy::cast_precision_loss)]
fn extent_to_f32(value: u32) -> f32 {
    value as f32
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn floor_clamp_u32(value: f32, lo: u32, hi: u32) -> u32 {
    if value <= extent_to_f32(lo) {
        lo
    } else if value >= extent_to_f32(hi) {
        hi
    } else {
        (value.floor() as u32).clamp(lo, hi)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn ceil_clamp_u32(value: f32, lo: u32, hi: u32) -> u32 {
    if value <= extent_to_f32(lo) {
        lo
    } else if value >= extent_to_f32(hi) {
        hi
    } else {
        (value.ceil() as u32).clamp(lo, hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_surface(
        w: u32,
        h: u32,
        rgba: [u8; 4],
        rev: u64,
    ) -> Result<LayerSurface, CompositorError> {
        let mut data = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..(w as usize) * (h as usize) {
            data.extend_from_slice(&rgba);
        }
        LayerSurface::new(w, h, Arc::from(data), rev)
    }

    fn pixel_at(output: &CompositeOutput, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (output.width as usize) + (x as usize)) * 4;
        [
            output.pixels[idx],
            output.pixels[idx + 1],
            output.pixels[idx + 2],
            output.pixels[idx + 3],
        ]
    }

    #[test]
    fn retained_layers_composite_scroll_fixed_clip_and_skip_unchanged_upload()
    -> Result<(), CompositorError> {
        let mut tree = LayerTree::default();
        // Scroll-coupled body layer (blue) at y=0..40, plus fixed header (red) at y=0..8.
        tree.upsert_layer(
            LayerId(1),
            solid_surface(16, 40, [0, 0, 255, 255], 1)?,
            LayerProps {
                scroll_coupled: true,
                ..LayerProps::default()
            },
        )?;
        tree.upsert_layer(
            LayerId(2),
            solid_surface(16, 8, [255, 0, 0, 255], 1)?,
            LayerProps {
                scroll_coupled: false,
                ..LayerProps::default()
            },
        )?;

        let mut scroll = ScrollPinch::new(16, 16, 16, 40)?;
        let frame1 = tree.composite_cpu(16, 16, [255, 255, 255, 255], &scroll)?;
        assert!(!frame1.skipped_unchanged_upload);
        assert_eq!(frame1.layers_composited, 2);
        assert_eq!(pixel_at(&frame1, 4, 4), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&frame1, 4, 12), [0, 0, 255, 255]);

        // Unchanged scene skips recomposition & surface upload.
        let frame_same = tree.composite_cpu(16, 16, [255, 255, 255, 255], &scroll)?;
        assert!(frame_same.skipped_unchanged_upload);
        assert_eq!(frame_same.layers_composited, 0);
        assert_eq!(frame_same.pixels, frame1.pixels);

        // Scrolling moves layer 1 while fixed layer 2 stays pinned, preserving hit-testing.
        scroll.scroll_by(0.0, 20.0)?;
        let hit_header = tree.hit_test(4.0, 4.0, &scroll)?;
        assert_eq!(hit_header, Some((LayerId(2), 4.0, 4.0)));
        let hit_body = tree.hit_test(4.0, 12.0, &scroll)?;
        assert_eq!(hit_body, Some((LayerId(1), 4.0, 32.0)));
        Ok(())
    }

    #[test]
    fn animations_advance_transform_opacity_respect_reduced_motion_and_report_completion()
    -> Result<(), CompositorError> {
        let mut tree = LayerTree::default();
        tree.upsert_layer(
            LayerId(10),
            solid_surface(8, 8, [0, 200, 0, 255], 1)?,
            LayerProps::default(),
        )?;
        tree.add_animation(LayerAnimation {
            layer_id: LayerId(10),
            property: AnimatedProperty::TranslateX,
            scalar: ScalarAnimation {
                start_ns: 0,
                duration_ns: 1_000,
                from: 0.0,
                to: 10.0,
            },
            completed: false,
        });
        tree.add_animation(LayerAnimation {
            layer_id: LayerId(10),
            property: AnimatedProperty::Opacity,
            scalar: ScalarAnimation {
                start_ns: 0,
                duration_ns: 1_000,
                from: 0.0,
                to: 1.0,
            },
            completed: false,
        });

        let clock = AnimationClock::new(100);
        assert_eq!(tree.next_animation_end_ns(100), Some(1_100));

        // Mid-flight at 50%: translate_x == 5.0, opacity == 0.5, not yet completed.
        let done_mid = tree.tick_animations(&clock, 600, MotionPreference::Full)?;
        assert_eq!(done_mid, Vec::new());
        assert!((tree.layers()[0].props.translate_x - 5.0).abs() < 1e-4);
        assert!((tree.layers()[0].props.opacity - 0.5).abs() < 1e-4);
        assert!(tree.has_active_animations());

        // Under Reduced motion, animations snap cleanly to final state and emit completion events.
        let done_reduced = tree.tick_animations(&clock, 700, MotionPreference::Reduced)?;
        assert_eq!(done_reduced.len(), 2);
        assert!((tree.layers()[0].props.translate_x - 10.0).abs() < 1e-4);
        assert!((tree.layers()[0].props.opacity - 1.0).abs() < 1e-4);
        assert!(!tree.has_active_animations());
        Ok(())
    }

    #[test]
    fn ineligible_effects_report_honest_cpu_fallback_and_budget_evicts_old_layers()
    -> Result<(), CompositorError> {
        let mut tree = LayerTree::new(128);
        tree.upsert_layer(
            LayerId(1),
            solid_surface(4, 4, [255, 0, 0, 255], 1)?, // 64 bytes
            LayerProps::default(),
        )?;
        tree.upsert_layer(
            LayerId(2),
            solid_surface(4, 4, [0, 255, 0, 255], 1)?, // 64 bytes -> 128 total
            LayerProps::default(),
        )?;
        assert_eq!(tree.total_bytes(), 128);
        tree.upsert_layer(
            LayerId(3),
            solid_surface(4, 4, [0, 0, 255, 255], 1)?, // 64 bytes -> evicts LayerId(1)
            LayerProps::default(),
        )?;
        assert_eq!(tree.total_bytes(), 128);
        assert_eq!(tree.layers().len(), 2);
        assert_eq!(tree.layers()[0].id, LayerId(2));

        tree.update_props(
            LayerId(3),
            LayerProps {
                fallback_reason: Some(LayerFallbackReason::BackdropFilter),
                ..LayerProps::default()
            },
        )?;
        assert_eq!(
            tree.check_fast_path(16, 16),
            LayerEligibility::CpuFallback(LayerFallbackReason::BackdropFilter)
        );
        let scroll = ScrollPinch::new(16, 16, 16, 16)?;
        assert!(tree.composite_cpu(16, 16, [0, 0, 0, 255], &scroll).is_err());

        tree.clear();
        assert_eq!(tree.total_bytes(), 0);
        assert_eq!(tree.layers().len(), 0);
        Ok(())
    }

    #[test]
    fn clip_and_opacity_preserve_hit_testing_and_blending() -> Result<(), CompositorError> {
        let mut tree = LayerTree::default();
        tree.upsert_layer(
            LayerId(1),
            solid_surface(16, 16, [0, 0, 200, 255], 1)?,
            LayerProps::default(),
        )?;
        tree.upsert_layer(
            LayerId(2),
            solid_surface(16, 16, [200, 0, 0, 255], 1)?,
            LayerProps {
                opacity: 0.5,
                clip: Some(LayerClip {
                    x: 4,
                    y: 4,
                    width: 8,
                    height: 8,
                }),
                ..LayerProps::default()
            },
        )?;
        let scroll = ScrollPinch::new(16, 16, 16, 16)?;
        let out = tree.composite_cpu(16, 16, [0, 0, 0, 255], &scroll)?;
        // Outside clip -> underlying layer 1 pixel and hit-test falls through to layer 1.
        assert_eq!(pixel_at(&out, 1, 1), [0, 0, 200, 255]);
        assert_eq!(
            tree.hit_test(1.0, 1.0, &scroll)?,
            Some((LayerId(1), 1.0, 1.0))
        );
        // Inside clip -> 50% red over opaque blue = [100, 0, 100, 255] and hits layer 2.
        assert_eq!(pixel_at(&out, 6, 6), [100, 0, 100, 255]);
        assert_eq!(
            tree.hit_test(6.0, 6.0, &scroll)?,
            Some((LayerId(2), 6.0, 6.0))
        );
        Ok(())
    }
}
