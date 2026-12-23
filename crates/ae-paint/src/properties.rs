//! `PaintNG`-style compositor property trees.
//!
//! Spec: Aux Engine SPEC §13 (Paint Property Trees); Chromium `PaintNG` design
//! invariants for Transform/Clip/Effect/Scroll tree separation (clean-room implementation).

use std::collections::{HashMap, HashSet};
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

/// Column-major 4x4 homogeneous transformation matrix.
///
/// Matches CSS Transforms Module Level 2 §10 ordering where `m[col * 4 + row]`
/// transforms column vector `[x, y, z, 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix4 {
    /// Column-major entries `[m11, m12, m13, m14, m21, ..., m44]`.
    pub m: [f32; 16],
}

impl Matrix4 {
    /// Identity 4x4 matrix.
    pub const IDENTITY: Self = Self {
        m: [
            1.0, 0.0, 0.0, 0.0, //
            0.0, 1.0, 0.0, 0.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ],
    };

    /// Constructs a matrix from column-major CSS `matrix3d()` values.
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if any entry is non-finite.
    pub fn from_cols(m: [f32; 16]) -> Result<Self, PaintError> {
        if !m.iter().all(|v| v.is_finite()) {
            return Err(PaintError::Validation(
                "3D transform matrix must have finite components".into(),
            ));
        }
        Ok(Self { m })
    }

    /// Promotes a 2D affine transform onto the `z = 0` plane.
    #[must_use]
    pub const fn from_affine(t: AffineTransform) -> Self {
        Self {
            m: [
                t.a, t.b, 0.0, 0.0, //
                t.c, t.d, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                t.e, t.f, 0.0, 1.0,
            ],
        }
    }

    /// 3D translation matrix.
    #[must_use]
    pub const fn translation(tx: f32, ty: f32, tz: f32) -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                tx, ty, tz, 1.0,
            ],
        }
    }

    /// 3D scale matrix.
    #[must_use]
    pub const fn scale(sx: f32, sy: f32, sz: f32) -> Self {
        Self {
            m: [
                sx, 0.0, 0.0, 0.0, //
                0.0, sy, 0.0, 0.0, //
                0.0, 0.0, sz, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Rotation around the X axis (CSS Transforms 2 §10.1).
    #[must_use]
    pub fn rotation_x(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, //
                0.0, cos, sin, 0.0, //
                0.0, -sin, cos, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Rotation around the Y axis (CSS Transforms 2 §10.1).
    #[must_use]
    pub fn rotation_y(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            m: [
                cos, 0.0, -sin, 0.0, //
                0.0, 1.0, 0.0, 0.0, //
                sin, 0.0, cos, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Rotation around the Z axis (CSS Transforms 1 §6).
    #[must_use]
    pub fn rotation_z(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self {
            m: [
                cos, sin, 0.0, 0.0, //
                -sin, cos, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }

    /// Rodrigues rotation around arbitrary axis `(x, y, z)` (CSS Transforms 2 §10.1).
    #[must_use]
    pub fn rotation_3d(x: f32, y: f32, z: f32, radians: f32) -> Self {
        let len = (x * x + y * y + z * z).sqrt();
        if len <= 1.0e-6 || !len.is_finite() {
            return Self::IDENTITY;
        }
        let ux = x / len;
        let uy = y / len;
        let uz = z / len;
        let (sin, cos) = radians.sin_cos();
        let one_minus_cos = 1.0 - cos;
        Self {
            m: [
                cos + ux * ux * one_minus_cos,
                uy * ux * one_minus_cos + uz * sin,
                uz * ux * one_minus_cos - uy * sin,
                0.0,
                ux * uy * one_minus_cos - uz * sin,
                cos + uy * uy * one_minus_cos,
                uz * uy * one_minus_cos + ux * sin,
                0.0,
                ux * uz * one_minus_cos + uy * sin,
                uy * uz * one_minus_cos - ux * sin,
                cos + uz * uz * one_minus_cos,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
            ],
        }
    }

    /// Perspective projection matrix with distance `d > 0` (CSS Transforms 2 §10.1).
    #[must_use]
    pub fn perspective(distance: f32) -> Self {
        let d = distance.max(1.0);
        Self {
            m: [
                1.0,
                0.0,
                0.0,
                0.0, //
                0.0,
                1.0,
                0.0,
                0.0, //
                0.0,
                0.0,
                1.0,
                -1.0 / d, //
                0.0,
                0.0,
                0.0,
                1.0,
            ],
        }
    }

    /// 2D skew matrix embedded in 3D space.
    #[must_use]
    pub fn skew(horiz_rad: f32, vert_rad: f32) -> Self {
        Self {
            m: [
                1.0,
                vert_rad.tan(),
                0.0,
                0.0,
                horiz_rad.tan(),
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
            ],
        }
    }

    /// Returns `self * rhs` (column-major product applying `rhs` first).
    #[must_use]
    pub fn multiply(self, rhs: Self) -> Self {
        let a = self.m;
        let b = rhs.m;
        let mut out = [0.0_f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[col * 4 + row] = a[row] * b[col * 4]
                    + a[4 + row] * b[col * 4 + 1]
                    + a[8 + row] * b[col * 4 + 2]
                    + a[12 + row] * b[col * 4 + 3];
            }
        }
        Self { m: out }
    }

    /// Flattens the matrix onto the `z = 0` plane (CSS Transforms 2 §4.1).
    ///
    /// Preserves `(x, y, w)` projection while discarding Z output so a `flat`
    /// parent does not tilt its child's depth back into 3D space.
    #[must_use]
    pub const fn flatten_to_2d(self) -> Self {
        let mut m = self.m;
        m[2] = 0.0;
        m[6] = 0.0;
        m[8] = 0.0;
        m[9] = 0.0;
        m[10] = 1.0;
        m[11] = 0.0;
        m[14] = 0.0;
        Self { m }
    }

    /// Whether this matrix has zero Z/perspective distortion (exact 2D affine).
    #[must_use]
    pub fn is_affine_2d(&self) -> bool {
        let m = self.m;
        let eps = 1.0e-5;
        m[2].abs() <= eps
            && m[3].abs() <= eps
            && m[6].abs() <= eps
            && m[7].abs() <= eps
            && m[8].abs() <= eps
            && m[9].abs() <= eps
            && m[11].abs() <= eps
            && m[14].abs() <= eps
            && (m[10] - 1.0).abs() <= eps
            && (m[15] - 1.0).abs() <= eps
    }

    /// Whether this matrix is within tolerance of [`Self::IDENTITY`].
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.m
            .iter()
            .zip(Self::IDENTITY.m.iter())
            .all(|(a, b)| (a - b).abs() <= 1.0e-5)
    }

    /// Extracts the 2D affine matrix when `self` has no perspective terms.
    #[must_use]
    pub fn to_affine_2d(&self) -> Option<AffineTransform> {
        let m = self.m;
        let eps = 1.0e-5;
        if m[3].abs() <= eps && m[7].abs() <= eps && (m[15] - 1.0).abs() <= eps {
            AffineTransform::new(m[0], m[1], m[4], m[5], m[12], m[13]).ok()
        } else {
            None
        }
    }

    /// Transforms a 3D point `(x, y, z, 1)` into homogeneous `(x', y', z', w')`.
    #[must_use]
    pub fn transform_point4(&self, x: f32, y: f32, z: f32) -> [f32; 4] {
        let m = self.m;
        [
            m[0] * x + m[4] * y + m[8] * z + m[12],
            m[1] * x + m[5] * y + m[9] * z + m[13],
            m[2] * x + m[6] * y + m[10] * z + m[14],
            m[3] * x + m[7] * y + m[11] * z + m[15],
        ]
    }

    /// Projects a point on the `z = 0` plane to `(x/w, y/w, z/w)`, returning
    /// `None` if the point lies at or behind the eye plane (`w <= 1e-4`).
    #[must_use]
    pub fn project_point(&self, x: f32, y: f32) -> Option<(f32, f32, f32)> {
        let [px, py, pz, pw] = self.transform_point4(x, y, 0.0);
        if !pw.is_finite() || pw <= 1.0e-4 {
            return None;
        }
        let inv_w = 1.0 / pw;
        let sx = px * inv_w;
        let sy = py * inv_w;
        let sz = pz * inv_w;
        (sx.is_finite() && sy.is_finite() && sz.is_finite()).then_some((sx, sy, sz))
    }

    /// Returns whether the back side of the `z = 0` plane faces the viewer
    /// at local point `(x, y)` (CSS Transforms 2 §4.3).
    #[must_use]
    pub fn is_backface_at(&self, x: f32, y: f32) -> bool {
        let (Some(p0), Some(px), Some(py)) = (
            self.project_point(x, y),
            self.project_point(x + 1.0, y),
            self.project_point(x, y + 1.0),
        ) else {
            // If behind the camera plane, fall back to the raw Z normal component.
            let m = self.m;
            return m[0] * m[5] - m[1] * m[4] < 0.0;
        };
        let cross = (px.0 - p0.0) * (py.1 - p0.1) - (px.1 - p0.1) * (py.0 - p0.0);
        cross < 0.0
    }

    /// Inverts the 3x3 planar homography mapping local `(x, y, 1)` on `z = 0`
    /// to projected screen `(x', y', w')` (used for hit testing and
    /// perspective-correct texture sampling).
    #[must_use]
    pub fn inverse_planar_homography(&self) -> Option<[f32; 9]> {
        let mat = self.m;
        // Row-major 3x3 homography H:
        // [ mat[0]  mat[4]  mat[12] ]
        // [ mat[1]  mat[5]  mat[13] ]
        // [ mat[3]  mat[7]  mat[15] ]
        let (h00, h01, h02) = (f64::from(mat[0]), f64::from(mat[4]), f64::from(mat[12]));
        let (h10, h11, h12) = (f64::from(mat[1]), f64::from(mat[5]), f64::from(mat[13]));
        let (h20, h21, h22) = (f64::from(mat[3]), f64::from(mat[7]), f64::from(mat[15]));
        let c00 = h11 * h22 - h12 * h21;
        let c01 = -(h10 * h22 - h12 * h20);
        let c02 = h10 * h21 - h11 * h20;
        let det = h00 * c00 + h01 * c01 + h02 * c02;
        if !det.is_finite() || det.abs() <= 1.0e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let out = [
            c00 * inv,
            -(h01 * h22 - h02 * h21) * inv,
            (h01 * h12 - h02 * h11) * inv,
            c01 * inv,
            (h00 * h22 - h02 * h20) * inv,
            -(h00 * h12 - h02 * h10) * inv,
            c02 * inv,
            -(h00 * h21 - h01 * h20) * inv,
            (h00 * h11 - h01 * h10) * inv,
        ];
        #[allow(clippy::cast_possible_truncation)]
        let narrow: [f32; 9] = out.map(|v| v as f32);
        narrow.iter().all(|v| v.is_finite()).then_some(narrow)
    }

    /// Applies an inverted 3x3 planar homography from [`Self::inverse_planar_homography`].
    #[must_use]
    pub fn apply_homography(inv: [f32; 9], point: Point) -> Option<Point> {
        let px = f64::from(point.x);
        let py = f64::from(point.y);
        let w = f64::from(inv[6]) * px + f64::from(inv[7]) * py + f64::from(inv[8]);
        if !w.is_finite() || w.abs() <= 1.0e-9 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let x = ((f64::from(inv[0]) * px + f64::from(inv[1]) * py + f64::from(inv[2])) / w) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let y = ((f64::from(inv[3]) * px + f64::from(inv[4]) * py + f64::from(inv[5])) / w) as f32;
        (x.is_finite() && y.is_finite()).then_some(Point { x, y })
    }

    /// Maps a screen-space point back onto the local `z = 0` plane.
    ///
    /// Returns `None` for the plane's mirror image behind the viewer: the
    /// recovered local point must re-project with positive homogeneous `w`,
    /// or it was never drawn (CSS Transforms 2 §10) and must not be hit.
    #[must_use]
    pub fn unproject_point(&self, point: Point) -> Option<Point> {
        let inv = self.inverse_planar_homography()?;
        let local = Self::apply_homography(inv, point)?;
        let w = self.transform_point4(local.x, local.y, 0.0)[3];
        (w.is_finite() && w > 0.0).then_some(local)
    }
}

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
    local_3d: HashMap<TransformNodeId, Matrix4>,
    perspective: HashMap<TransformNodeId, Matrix4>,
    preserve_3d: HashSet<TransformNodeId>,
    backface_hidden: HashSet<TransformNodeId>,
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
            local_3d: HashMap::new(),
            perspective: HashMap::new(),
            preserve_3d: HashSet::new(),
            backface_hidden: HashSet::new(),
        }
    }

    /// Inserts a child transform node carrying a full 4x4 homogeneous matrix.
    ///
    /// # Errors
    /// Returns [`PaintError`] if the parent id is invalid or `matrix` has non-finite entries.
    pub fn insert_3d(
        &mut self,
        parent: TransformNodeId,
        matrix: Matrix4,
    ) -> Result<TransformNodeId, PaintError> {
        let _ = Matrix4::from_cols(matrix.m)?;
        let affine = matrix.to_affine_2d().unwrap_or(AffineTransform::IDENTITY);
        let id = self.insert(parent, affine)?;
        if !matrix.is_affine_2d() {
            self.local_3d.insert(id, matrix);
        }
        Ok(id)
    }

    /// Records a container's `perspective` projection matrix applied to direct
    /// children (CSS Transforms 2 §3.1).
    pub fn set_perspective(&mut self, id: TransformNodeId, matrix: Matrix4) {
        self.perspective.insert(id, matrix);
    }

    /// The container `perspective` matrix recorded at `id`, when any.
    #[must_use]
    pub fn perspective_of(&self, id: TransformNodeId) -> Option<Matrix4> {
        self.perspective.get(&id).copied()
    }

    /// Whether `id` establishes a 3D rendering context (`preserve-3d`).
    #[must_use]
    pub fn is_preserve_3d(&self, id: TransformNodeId) -> bool {
        self.preserve_3d.contains(&id)
    }

    /// Updates an existing node's full 4x4 local matrix and container
    /// `perspective` in place (compositor-only animation retargeting of 3D
    /// transforms, CSS Transforms 2 §3).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if `id` is out of range or `matrix`
    /// has non-finite entries.
    pub fn set_local_3d(
        &mut self,
        id: TransformNodeId,
        matrix: Matrix4,
        perspective: Option<Matrix4>,
    ) -> Result<(), PaintError> {
        let _ = Matrix4::from_cols(matrix.m)?;
        let affine = matrix.to_affine_2d().unwrap_or(AffineTransform::IDENTITY);
        self.set_local(id, affine)?;
        if matrix.is_affine_2d() {
            self.local_3d.remove(&id);
        } else {
            self.local_3d.insert(id, matrix);
        }
        match perspective {
            Some(p) => {
                let _ = Matrix4::from_cols(p.m)?;
                self.perspective.insert(id, p);
            }
            None => {
                self.perspective.remove(&id);
            }
        }
        Ok(())
    }

    /// Marks `id` as establishing a 3D rendering context (`transform-style: preserve-3d`).
    pub fn set_preserve_3d(&mut self, id: TransformNodeId) {
        self.preserve_3d.insert(id);
    }

    /// Marks `id` as hiding its back face when rotated away from the viewer.
    pub fn set_backface_hidden(&mut self, id: TransformNodeId) {
        self.backface_hidden.insert(id);
    }

    /// Fast O(1) check whether the entire tree contains only 2D affine transforms.
    #[must_use]
    pub fn is_all_2d(&self) -> bool {
        // `backface-visibility: hidden` without any 3D matrix or perspective
        // can never face away (CSS Transforms 2 §4), so it stays on the 2D
        // paths and renders pixel-identically to untransformed content.
        self.local_3d.is_empty() && self.perspective.is_empty()
    }

    /// Returns whether `id` or any of its ancestors carries a 3D matrix,
    /// perspective projection, or `backface-visibility: hidden`.
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] on invalid ids or cycles.
    pub fn has_3d(&self, mut id: TransformNodeId) -> Result<bool, PaintError> {
        if self.is_all_2d() {
            return Ok(false);
        }
        let mut hops = 0usize;
        while hops <= self.nodes.len() {
            if self.local_3d.contains_key(&id) {
                return Ok(true);
            }
            let node = self.node(id)?;
            let Some(parent) = node.parent else {
                return Ok(false);
            };
            if self.perspective.contains_key(&parent) {
                return Ok(true);
            }
            if parent == id {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            id = parent;
            hops += 1;
        }
        Ok(false)
    }

    /// Composes `id`'s matrix within its own 3D rendering context: its local
    /// matrix, the direct parent's `perspective`, and the locals of
    /// `preserve-3d` ancestors up to the context boundary. Transforms above a
    /// flattening ancestor never flip an element's facing, because flattened
    /// content is repainted in that ancestor's plane (CSS Transforms 2 §4:
    /// only transforms that affect the element within its rendering context
    /// are relevant to `backface-visibility`).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] on invalid ids or cycles.
    pub fn context_matrix(&self, id: TransformNodeId) -> Result<Matrix4, PaintError> {
        let mut acc = self.local_3d(id)?;
        let mut cur = id;
        let mut hops = 0usize;
        loop {
            if hops > self.nodes.len() {
                return Err(PaintError::Validation(
                    "transform tree contains a cycle".into(),
                ));
            }
            let node = self.node(cur)?;
            let Some(parent) = node.parent else {
                return Ok(acc);
            };
            if parent == cur {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            if let Some(&persp) = self.perspective.get(&parent) {
                acc = persp.multiply(acc);
            }
            if !self.preserve_3d.contains(&parent) {
                return Ok(acc);
            }
            acc = self.local_3d(parent)?.multiply(acc);
            cur = parent;
            hops += 1;
        }
    }

    /// Returns whether `id` hides its back face when facing away from the viewer.
    #[must_use]
    pub fn is_backface_hidden(&self, id: TransformNodeId) -> bool {
        self.backface_hidden.contains(&id)
    }

    /// Whether content at `(x, y)` in `id`'s local space is hidden because
    /// `id` or an ancestor with `backface-visibility: hidden` shows its back
    /// face there.
    ///
    /// Spec: CSS Transforms 2 §4 — a flat child flattens into its parent's
    /// plane, so it shares that plane's facing; the sample point is carried
    /// into each ancestor's local space the same way [`Self::to_root_3d`]
    /// composes matrices (perspective applied when crossing to the parent).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] on invalid ids or cycles.
    pub fn is_hidden_backface_at(
        &self,
        id: TransformNodeId,
        x: f32,
        y: f32,
    ) -> Result<bool, PaintError> {
        if self.backface_hidden.is_empty() {
            return Ok(false);
        }
        let mut cur = id;
        let (mut px, mut py) = (x, y);
        let mut hops = 0usize;
        let mut own_plane = true;
        loop {
            if hops > self.nodes.len() {
                return Err(PaintError::Validation(
                    "transform tree contains a cycle".into(),
                ));
            }
            // A `preserve-3d` ancestor keeps its children as separate planes,
            // so its own `backface-visibility: hidden` never hides them; the
            // node's own flag (first iteration) always applies.
            let flag_applies = own_plane || !self.preserve_3d.contains(&cur);
            own_plane = false;
            if flag_applies
                && self.backface_hidden.contains(&cur)
                && self.context_matrix(cur)?.is_backface_at(px, py)
            {
                return Ok(true);
            }
            let node = self.node(cur)?;
            let Some(parent) = node.parent else {
                return Ok(false);
            };
            if parent == cur {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            // Carry the sample point into the parent's local input space.
            let mut carried = self.local_3d(cur)?.transform_point4(px, py, 0.0);
            if let Some(persp) = self.perspective.get(&parent) {
                let [cx, cy, cz, cw] = carried;
                carried = persp.transform_point4(cx / cw.max(1.0e-6), cy / cw.max(1.0e-6), cz);
            }
            let w = carried[3];
            if !w.is_finite() || w.abs() <= 1.0e-6 {
                return Ok(false);
            }
            px = carried[0] / w;
            py = carried[1] / w;
            cur = parent;
            hops += 1;
        }
    }

    /// Returns the outermost `preserve-3d` rendering context root containing `id`,
    /// or `None` if `id` does not participate in a `preserve-3d` scene. A
    /// `preserve-3d` element whose parent is `flat` establishes a context and is
    /// one of its planes.
    ///
    /// Spec: CSS Transforms 2 §4.1 (3D Rendering Context).
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if `id` is out of range or cyclic.
    pub fn preserve_3d_context_root(
        &self,
        mut id: TransformNodeId,
    ) -> Result<Option<TransformNodeId>, PaintError> {
        if self.preserve_3d.is_empty() {
            return Ok(None);
        }
        let establishes = self.preserve_3d.contains(&id)
            && self
                .node(id)?
                .parent
                .is_some_and(|parent| !self.preserve_3d.contains(&parent));
        if establishes {
            return Ok(Some(id));
        }
        let mut context_root: Option<TransformNodeId> = None;
        let mut hops = 0usize;
        while hops <= self.nodes.len() {
            let node = self.node(id)?;
            let Some(parent) = node.parent else {
                break;
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            if self.preserve_3d.contains(&parent) {
                context_root = Some(parent);
            } else {
                // Once we reach a `flat` parent above a `preserve-3d` chain, stop.
                if context_root.is_some() {
                    break;
                }
            }
            id = parent;
            hops += 1;
        }
        Ok(context_root)
    }

    /// Returns the local 4x4 matrix stored at `id`.
    ///
    /// # Errors
    /// Returns [`PaintError::Validation`] if `id` is out of range.
    pub fn local_3d(&self, id: TransformNodeId) -> Result<Matrix4, PaintError> {
        if let Some(m) = self.local_3d.get(&id) {
            return Ok(*m);
        }
        Ok(Matrix4::from_affine(self.node(id)?.local))
    }

    /// Composes full 4x4 transform from `id` to root space, honoring container
    /// `perspective` matrices and flattening across `transform-style: flat`
    /// boundaries per CSS Transforms 2 §2.1 & §3.1.
    ///
    /// # Errors
    /// Returns an error if any id in the parent chain is invalid.
    pub fn to_root_3d(&self, id: TransformNodeId) -> Result<Matrix4, PaintError> {
        self.compose_3d(&self.chain_to(id, TransformNodeId::ROOT)?)
    }

    /// [`Self::to_root_3d`] for ordering planes within `id`'s 3D rendering
    /// context. Screen `x`, `y` and `w` match `to_root_3d`, while `z` keeps the
    /// depth within the context, which the flat element containing the context
    /// root would otherwise discard before the planes are compared.
    ///
    /// Spec: CSS Transforms 2 §4.1 (planes are sorted inside the context, and
    /// the result is then flattened into the containing element's plane).
    ///
    /// # Errors
    /// Returns an error if any id in the parent chain is invalid.
    pub fn context_depth_matrix(&self, id: TransformNodeId) -> Result<Matrix4, PaintError> {
        let Some(root) = self.preserve_3d_context_root(id)? else {
            return self.to_root_3d(id);
        };
        let Some(parent) = self.node(root)?.parent else {
            return self.to_root_3d(id);
        };
        let mut inner = self.compose_3d(&self.chain_to(id, root)?)?;
        if let Some(&persp) = self.perspective.get(&parent) {
            inner = persp.multiply(inner);
        }
        Ok(self.to_root_3d(parent)?.flatten_to_2d().multiply(inner))
    }

    /// `id` and its ancestors, ending at `last` (or the root).
    fn chain_to(
        &self,
        mut id: TransformNodeId,
        last: TransformNodeId,
    ) -> Result<Vec<TransformNodeId>, PaintError> {
        let mut chain = Vec::new();
        loop {
            let node = self.node(id)?;
            chain.push(id);
            let Some(parent) = node.parent.filter(|_| id != last) else {
                return Ok(chain);
            };
            if parent == id {
                return Err(PaintError::Validation(
                    "transform tree contains a self-cycle".into(),
                ));
            }
            id = parent;
        }
    }

    /// Composes `chain` (leaf first) into the space above its last node.
    fn compose_3d(&self, chain: &[TransformNodeId]) -> Result<Matrix4, PaintError> {
        // Compose bottom-up from the leaf so each `flat` ancestor flattens its
        // accumulated descendant matrix before applying its own transform.
        let mut acc = Matrix4::IDENTITY;
        for (idx, &node_id) in chain.iter().enumerate() {
            let local = self.local_3d(node_id)?;
            acc = local.multiply(acc);
            if let Some(&parent_id) = chain.get(idx + 1) {
                if let Some(&persp) = self.perspective.get(&parent_id) {
                    acc = persp.multiply(acc);
                }
                if parent_id != TransformNodeId::ROOT && !self.preserve_3d.contains(&parent_id) {
                    acc = acc.flatten_to_2d();
                }
            }
        }
        Ok(acc)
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

    /// Applies `change` to every registered group mask.
    pub(crate) fn map_masks(&mut self, change: impl FnMut(&mut GroupMask)) {
        self.masks.iter_mut().for_each(change);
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
