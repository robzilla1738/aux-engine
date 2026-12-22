//! `PaintNG`-style compositor property trees.
//!
//! Spec: Aux Engine SPEC §13 (Paint Property Trees); Chromium `PaintNG` design
//! invariants for Transform/Clip/Effect/Scroll tree separation (clean-room implementation).

use std::sync::Arc;

use ae_raster::{AffineTransform, BlendMode, FillRule, Image, LinearColor, Path, Point, Rect};

macro_rules! tree_id {
    ($name:ident) => {
        /// Dense index into the owning property tree.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);

        impl $name {
            /// Root node index.
            pub const ROOT: Self = Self(0);

            /// Dense index.
            #[must_use]
            pub const fn index(self) -> usize {
                self.0 as usize
            }
        }
    };
}

tree_id!(TransformNodeId);
tree_id!(ClipNodeId);
tree_id!(EffectNodeId);
tree_id!(ScrollNodeId);

/// Transform property node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformNode {
    /// Parent transform node (`None` only for root).
    pub parent: Option<TransformNodeId>,
    /// Local transform relative to parent.
    pub local: AffineTransform,
}

/// Paint transform tree. Transform/scroll/opacity updates can retarget compositor
/// nodes without invalidating cached geometry.
#[derive(Debug, Clone)]
pub struct TransformTree {
    nodes: Vec<TransformNode>,
}

impl Default for TransformTree {
    fn default() -> Self {
        Self::new()
    }
}

impl TransformTree {
    /// Creates a tree with an identity root.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: vec![TransformNode {
                parent: None,
                local: AffineTransform::IDENTITY,
            }],
        }
    }

    /// Inserts a child transform node.
    ///
    /// # Errors
    /// Returns [`PaintError`] if the parent id is invalid.
    pub fn insert(
        &mut self,
        parent: TransformNodeId,
        local: AffineTransform,
    ) -> Result<TransformNodeId, PaintError> {
        self.node(parent)?;
        let id = TransformNodeId(u32::try_from(self.nodes.len()).map_err(|_| {
            PaintError::Validation("transform tree exceeds u32 node capacity".into())
        })?);
        self.nodes.push(TransformNode {
            parent: Some(parent),
            local,
        });
        Ok(id)
    }

    /// Updates an existing transform node's local matrix in place (for
    /// compositor-only animation retargeting without rebuilding display items).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if `id` is out of range or `local`
    /// has non-finite entries.
    pub fn set_local(
        &mut self,
        id: TransformNodeId,
        local: AffineTransform,
    ) -> Result<(), PaintError> {
        if ![local.a, local.b, local.c, local.d, local.e, local.f]
            .iter()
            .all(|v| v.is_finite())
        {
            return Err(PaintError::Validation(
                "transform matrix must have finite components".into(),
            ));
        }
        let node = self
            .nodes
            .get_mut(id.index())
            .ok_or_else(|| PaintError::Validation(format!("invalid transform node {}", id.0)))?;
        node.local = local;
        Ok(())
    }

    /// Returns whether `ancestor` equals `id` or appears on `id`'s parent chain.
    #[must_use]
    pub fn is_ancestor_of(&self, ancestor: TransformNodeId, mut id: TransformNodeId) -> bool {
        let mut hops = 0usize;
        while hops <= self.nodes.len() {
            if id == ancestor {
                return true;
            }
            let Some(node) = self.nodes.get(id.index()) else {
                return false;
            };
            let Some(parent) = node.parent else {
                return false;
            };
            if parent == id {
                return false;
            }
            id = parent;
            hops += 1;
        }
        false
    }

    /// Returns a node or structured error.
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] when `id` is out of range.
    pub fn node(&self, id: TransformNodeId) -> Result<TransformNode, PaintError> {
        self.nodes
            .get(id.index())
            .copied()
            .ok_or_else(|| PaintError::Validation(format!("invalid transform node {}", id.0)))
    }

    /// Composes transform from local user space to device/root space.
    ///
    /// # Errors
    /// Returns an error if any id in the parent chain is invalid.
    pub fn to_root(&self, mut id: TransformNodeId) -> Result<AffineTransform, PaintError> {
        let mut chain = Vec::new();
        loop {
            let node = self.node(id)?;
            chain.push(node.local);
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        let mut world = AffineTransform::IDENTITY;
        for local in chain.iter().rev() {
            world = world.multiply(*local);
        }
        Ok(world)
    }
}

/// Clip shape attached to a clip tree node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipShape {
    /// Axis-aligned rectangle in local paint space.
    Rect(Rect),
    /// Uniformly rounded rectangle.
    RoundedRect {
        /// Rectangle bounds.
        rect: Rect,
        /// Uniform corner radius in CSS pixels.
        radius: f32,
    },
    /// Rounded rectangle with per-corner elliptical radii
    /// (`[top-left, top-right, bottom-right, bottom-left]`).
    EllipticalRoundedRect {
        /// Rectangle bounds.
        rect: Rect,
        /// Per-corner `(rx, ry)` radii in CSS pixels.
        radii: [(f32, f32); 4],
    },
    /// Arbitrary vector clip path stored inside [`ClipTree`]'s side table so
    /// [`ClipShape`] and [`ClipNode`] remain compact and `Copy`.
    Path {
        /// Dense path index in [`ClipTree`].
        id: u32,
        /// Fill rule (`nonzero` or `evenodd`).
        fill_rule: FillRule,
    },
}

/// Clip property node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipNode {
    /// Parent clip node.
    pub parent: Option<ClipNodeId>,
    /// Transform node defining the coordinate space of `shape`.
    pub transform: TransformNodeId,
    /// Local clip shape.
    pub shape: ClipShape,
}

/// Paint clip tree.
#[derive(Debug, Clone)]
pub struct ClipTree {
    nodes: Vec<ClipNode>,
    paths: Vec<Path>,
}

impl Default for ClipTree {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipTree {
    /// Creates a tree with an effectively infinite root represented as no clip.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: vec![],
            paths: vec![],
        }
    }

    /// Registers an arbitrary vector path for [`ClipShape::Path`].
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if the path table overflows `u32`.
    pub fn insert_path(&mut self, path: Path) -> Result<u32, PaintError> {
        let id = u32::try_from(self.paths.len())
            .map_err(|_| PaintError::Validation("clip path table exceeds u32 capacity".into()))?;
        self.paths.push(path);
        Ok(id)
    }

    /// Looks up a registered vector clip path by id.
    #[must_use]
    pub fn path(&self, id: u32) -> Option<&Path> {
        self.paths.get(id as usize)
    }

    /// Inserts a clip node. [`ClipNodeId::ROOT`] is invalid for this tree; use
    /// `None` in [`DisplayItem`] for no clip.
    ///
    /// # Errors
    /// Returns an error if the parent id is invalid or the tree overflows.
    pub fn insert(
        &mut self,
        parent: Option<ClipNodeId>,
        transform: TransformNodeId,
        shape: ClipShape,
    ) -> Result<ClipNodeId, PaintError> {
        if let Some(parent) = parent {
            self.node(parent)?;
        }
        let raw = u32::try_from(self.nodes.len())
            .map_err(|_| PaintError::Validation("clip tree exceeds u32 node capacity".into()))?;
        let id = ClipNodeId(raw);
        self.nodes.push(ClipNode {
            parent,
            transform,
            shape,
        });
        Ok(id)
    }

    /// Returns a clip node.
    ///
    /// # Errors
    /// Returns an error when `id` is out of range.
    pub fn node(&self, id: ClipNodeId) -> Result<ClipNode, PaintError> {
        self.nodes
            .get(id.index())
            .copied()
            .ok_or_else(|| PaintError::Validation(format!("invalid clip node {}", id.0)))
    }

    /// Ordered shapes from outermost ancestor to `id`.
    ///
    /// # Errors
    /// Returns an error for invalid ids or cycles.
    pub fn chain(&self, mut id: ClipNodeId) -> Result<Vec<ClipNode>, PaintError> {
        let mut chain = Vec::new();
        loop {
            let node = self.node(id)?;
            chain.push(node);
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "clip tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        chain.reverse();
        Ok(chain)
    }
}

/// Filter effect currently represented by the effect tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterEffect {
    /// No filter graph effect.
    None,
    /// `invert(amount)` component transfer. `amount` is the CSS number
    /// (`1` is `100%`). Applied when the group is composited.
    Invert {
        /// Transfer amount. `0` leaves samples unchanged.
        amount: f32,
    },
    /// `grayscale(amount)` color-matrix desaturation in `[0, 1]` (CSS Filter
    /// Effects 1 §6 and §9.3). `0` leaves samples unchanged; `1` is full Rec.709
    /// luminance grayscale.
    Grayscale {
        /// Desaturation amount clamped to `[0, 1]`.
        amount: f32,
    },
    /// Gaussian blur radius in CSS pixels.
    Blur {
        /// Gaussian standard deviation.
        radius: f32,
    },
    /// `brightness(amount)`.
    Brightness {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `contrast(amount)`.
    Contrast {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `saturate(amount)`.
    Saturate {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `sepia(amount)` in `[0, 1]`.
    Sepia {
        /// Amount (`0` is identity).
        amount: f32,
    },
    /// `hue-rotate(angle)` in degrees.
    HueRotate {
        /// Angle in degrees.
        degrees: f32,
    },
    /// `opacity(amount)` in `[0, 1]`.
    Opacity {
        /// Multiplier (`1` is identity).
        amount: f32,
    },
    /// `drop-shadow(dx dy blur color)` (CSS Filter Effects 1 §9).
    DropShadow {
        /// Horizontal offset in CSS pixels.
        dx: f32,
        /// Vertical offset in CSS pixels.
        dy: f32,
        /// Gaussian blur standard deviation in CSS pixels.
        blur: f32,
        /// Linear-light straight-alpha shadow color.
        color: LinearColor,
    },
}

/// Pre-composited group alpha mask attached to an [`EffectNode`].
///
/// Spec: CSS Masking Module Level 1 §§5, 7.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupMask {
    /// Straight-alpha RGBA8 mask image (composited via `DestinationIn` alpha).
    pub image: Arc<Image>,
    /// Mask coverage rectangle in document coordinates (`mask-clip` area).
    pub rect: Rect,
}

/// Effect property node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectNode {
    /// Parent effect node.
    pub parent: Option<EffectNodeId>,
    /// Local opacity multiplier in `[0, 1]`.
    pub opacity: f32,
    /// Filter effect applied by this node.
    pub filter: FilterEffect,
    /// CSS `mix-blend-mode` operator applied when compositing onto parent.
    pub blend_mode: BlendMode,
    /// Optional index into [`EffectTree`]'s group mask table.
    pub mask_id: Option<u32>,
}

/// Paint effect tree.
#[derive(Debug, Clone)]
pub struct EffectTree {
    nodes: Vec<EffectNode>,
    masks: Vec<GroupMask>,
}

impl Default for EffectTree {
    fn default() -> Self {
        Self::new()
    }
}

impl EffectTree {
    /// Creates an identity opacity root.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: vec![EffectNode {
                parent: None,
                opacity: 1.0,
                filter: FilterEffect::None,
                blend_mode: BlendMode::Normal,
                mask_id: None,
            }],
            masks: vec![],
        }
    }

    /// Registers a [`GroupMask`] for attachment to an [`EffectNode`].
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if the mask table overflows `u32`.
    pub fn insert_mask(&mut self, mask: GroupMask) -> Result<u32, PaintError> {
        let id = u32::try_from(self.masks.len())
            .map_err(|_| PaintError::Validation("effect mask table exceeds u32 capacity".into()))?;
        self.masks.push(mask);
        Ok(id)
    }

    /// Looks up a registered group mask by id.
    #[must_use]
    pub fn mask(&self, id: u32) -> Option<&GroupMask> {
        self.masks.get(id as usize)
    }

    /// Updates an existing effect node's opacity and filter in place (for
    /// compositor-only animation retargeting without rebuilding display items).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if `id` is out of range or `opacity`
    /// is outside `[0, 1]`.
    pub fn set_node(
        &mut self,
        id: EffectNodeId,
        opacity: f32,
        filter: FilterEffect,
    ) -> Result<(), PaintError> {
        validate_opacity(opacity)?;
        let node = self
            .nodes
            .get_mut(id.index())
            .ok_or_else(|| PaintError::Validation(format!("invalid effect node {}", id.0)))?;
        node.opacity = opacity;
        node.filter = filter;
        Ok(())
    }

    /// Returns whether `ancestor` equals `id` or appears on `id`'s parent chain.
    #[must_use]
    pub fn is_ancestor_of(&self, ancestor: EffectNodeId, mut id: EffectNodeId) -> bool {
        let mut hops = 0usize;
        while hops <= self.nodes.len() {
            if id == ancestor {
                return true;
            }
            let Some(node) = self.nodes.get(id.index()) else {
                return false;
            };
            let Some(parent) = node.parent else {
                return false;
            };
            if parent == id {
                return false;
            }
            id = parent;
            hops += 1;
        }
        false
    }

    /// Inserts an effect child node.
    ///
    /// # Errors
    /// Returns errors for invalid parent, invalid opacity, or capacity overflow.
    pub fn insert(
        &mut self,
        parent: EffectNodeId,
        opacity: f32,
        filter: FilterEffect,
    ) -> Result<EffectNodeId, PaintError> {
        self.insert_full(parent, opacity, filter, BlendMode::Normal, None)
    }

    /// Inserts an effect child node with an explicit blend mode and optional group mask.
    ///
    /// # Errors
    /// Returns errors for invalid parent, invalid opacity, or capacity overflow.
    pub fn insert_full(
        &mut self,
        parent: EffectNodeId,
        opacity: f32,
        filter: FilterEffect,
        blend_mode: BlendMode,
        mask_id: Option<u32>,
    ) -> Result<EffectNodeId, PaintError> {
        self.node(parent)?;
        validate_opacity(opacity)?;
        let id =
            EffectNodeId(u32::try_from(self.nodes.len()).map_err(|_| {
                PaintError::Validation("effect tree exceeds u32 node capacity".into())
            })?);
        self.nodes.push(EffectNode {
            parent: Some(parent),
            opacity,
            filter,
            blend_mode,
            mask_id,
        });
        Ok(id)
    }

    /// Returns an effect node.
    ///
    /// # Errors
    /// Returns an error when `id` is out of range.
    pub fn node(&self, id: EffectNodeId) -> Result<EffectNode, PaintError> {
        self.nodes
            .get(id.index())
            .copied()
            .ok_or_else(|| PaintError::Validation(format!("invalid effect node {}", id.0)))
    }

    /// Composes opacity through all ancestors.
    ///
    /// # Errors
    /// Returns errors for invalid ids or invalid stored opacity.
    pub fn opacity_to_root(&self, mut id: EffectNodeId) -> Result<f32, PaintError> {
        let mut opacity = 1.0_f32;
        loop {
            let node = self.node(id)?;
            validate_opacity(node.opacity)?;
            opacity *= node.opacity;
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "effect tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        Ok(opacity)
    }

    /// Returns effect ids from outermost ancestor to `id`.
    ///
    /// # Errors
    /// Returns errors for invalid ids or cycles.
    pub fn chain_ids_to_root(&self, mut id: EffectNodeId) -> Result<Vec<EffectNodeId>, PaintError> {
        let mut chain = Vec::new();
        loop {
            let node = self.node(id)?;
            chain.push(id);
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "effect tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        chain.reverse();
        Ok(chain)
    }

    /// Returns the nearest ancestor-or-self node that introduces group opacity.
    ///
    /// # Errors
    /// Returns errors for invalid ids, invalid opacity, or cycles.
    pub fn nearest_opacity_group(
        &self,
        id: EffectNodeId,
    ) -> Result<Option<EffectNodeId>, PaintError> {
        let mut result = None;
        for effect_id in self.chain_ids_to_root(id)? {
            let opacity = self.node(effect_id)?.opacity;
            validate_opacity(opacity)?;
            if opacity < 1.0 {
                result = Some(effect_id);
            }
        }
        Ok(result)
    }

    /// Returns all filters from outermost ancestor to `id`.
    ///
    /// # Errors
    /// Returns errors for invalid ids or cycles.
    pub fn filters_to_root(&self, mut id: EffectNodeId) -> Result<Vec<FilterEffect>, PaintError> {
        let mut chain = Vec::new();
        loop {
            let node = self.node(id)?;
            chain.push(node.filter);
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "effect tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        chain.reverse();
        Ok(chain)
    }
}

fn validate_opacity(opacity: f32) -> Result<(), PaintError> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(PaintError::Validation(
            "effect opacity must be finite and in [0, 1]".into(),
        ));
    }
    Ok(())
}

/// Scroll property node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollNode {
    /// Parent scroll node.
    pub parent: Option<ScrollNodeId>,
    /// Current scroll offset in CSS pixels.
    pub offset: Point,
}

/// Paint scroll tree.
#[derive(Debug, Clone)]
pub struct ScrollTree {
    nodes: Vec<ScrollNode>,
}

impl Default for ScrollTree {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollTree {
    /// Creates a zero-offset root.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: vec![ScrollNode {
                parent: None,
                offset: Point { x: 0.0, y: 0.0 },
            }],
        }
    }

    /// Inserts a scroll child node.
    ///
    /// # Errors
    /// Returns errors for invalid parent, non-finite offset, or capacity overflow.
    pub fn insert(
        &mut self,
        parent: ScrollNodeId,
        offset: Point,
    ) -> Result<ScrollNodeId, PaintError> {
        self.node(parent)?;
        if !offset.x.is_finite() || !offset.y.is_finite() {
            return Err(PaintError::Validation(
                "scroll offset must be finite".into(),
            ));
        }
        let id =
            ScrollNodeId(u32::try_from(self.nodes.len()).map_err(|_| {
                PaintError::Validation("scroll tree exceeds u32 node capacity".into())
            })?);
        self.nodes.push(ScrollNode {
            parent: Some(parent),
            offset,
        });
        Ok(id)
    }

    /// Returns a scroll node.
    ///
    /// # Errors
    /// Returns an error when `id` is invalid.
    pub fn node(&self, id: ScrollNodeId) -> Result<ScrollNode, PaintError> {
        self.nodes
            .get(id.index())
            .copied()
            .ok_or_else(|| PaintError::Validation(format!("invalid scroll node {}", id.0)))
    }

    /// Cumulative ancestor scroll offset.
    ///
    /// # Errors
    /// Returns errors for invalid ids or cycles.
    pub fn offset_to_root(&self, mut id: ScrollNodeId) -> Result<Point, PaintError> {
        let mut x = 0.0_f32;
        let mut y = 0.0_f32;
        loop {
            let node = self.node(id)?;
            x += node.offset.x;
            y += node.offset.y;
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "scroll tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
        Ok(Point { x, y })
    }

    /// Scroll translation to apply to content (negative cumulative offset).
    ///
    /// Spec: CSS Overflow 3 §3 (scrolling box content origin movement).
    ///
    /// # Errors
    /// Returns errors for invalid ids.
    pub fn content_transform(&self, id: ScrollNodeId) -> Result<AffineTransform, PaintError> {
        let offset = self.offset_to_root(id)?;
        Ok(AffineTransform::translation(-offset.x, -offset.y))
    }
}

/// Error type shared by property tree modules.
use crate::PaintError;
