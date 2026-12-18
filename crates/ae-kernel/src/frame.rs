//! Out-of-process frame geometry.
//!
//! The tree stores process ids and axis-aligned boxes. It does not store DOM
//! nodes, so a child frame's document heap stays in its own process.
//!
//! Spec: Aux Engine SPEC §4 (OOPIF hit-testing, focus traversal, scroll).

use std::collections::HashMap;
use std::fmt;

use ae_base::{FrameId, ProcessId};

use crate::assign::AgentClusterKey;

const MAX_EXTENT: f32 = 1_048_576.0;
const MAX_FRAME_DEPTH: usize = 64;

/// A point in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramePoint {
    /// Horizontal CSS pixel.
    pub x: f32,
    /// Vertical CSS pixel.
    pub y: f32,
}

/// Axis-aligned iframe box in the parent's content coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameBox {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl FrameBox {
    /// Validates a finite, non-empty box inside the coordinate limit.
    ///
    /// # Errors
    /// Returns [`FrameError::NonFinite`] or [`FrameError::InvalidRect`].
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Result<Self, FrameError> {
        if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
            return Err(FrameError::NonFinite);
        }
        if x < -MAX_EXTENT
            || y < -MAX_EXTENT
            || x > MAX_EXTENT
            || y > MAX_EXTENT
            || width <= 0.0
            || height <= 0.0
            || width > MAX_EXTENT
            || height > MAX_EXTENT
        {
            return Err(FrameError::InvalidRect);
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// Left edge in the parent content space.
    #[must_use]
    pub const fn x(self) -> f32 {
        self.x
    }

    /// Top edge in the parent content space.
    #[must_use]
    pub const fn y(self) -> f32 {
        self.y
    }

    /// Width in CSS pixels.
    #[must_use]
    pub const fn width(self) -> f32 {
        self.width
    }

    /// Height in CSS pixels.
    #[must_use]
    pub const fn height(self) -> f32 {
        self.height
    }

    /// Whether `point` lies in the half-open box.
    #[must_use]
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

/// Failure while building or querying the frame tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// No frame with that id.
    MissingFrame,
    /// The child id is already in the tree.
    DuplicateFrame,
    /// A coordinate was NaN or infinite.
    NonFinite,
    /// A box was empty or outside the coordinate limit.
    InvalidRect,
    /// Nesting exceeded [`MAX_FRAME_DEPTH`].
    TooDeep,
    /// The frame id counter would wrap.
    TooManyFrames,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFrame => f.write_str("frame is not in the tree"),
            Self::DuplicateFrame => f.write_str("frame id is already in the tree"),
            Self::NonFinite => f.write_str("frame coordinate is not finite"),
            Self::InvalidRect => f.write_str("frame box is empty or out of range"),
            Self::TooDeep => f.write_str("frame nesting is too deep"),
            Self::TooManyFrames => f.write_str("frame id space is exhausted"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Deepest frame under a root-viewport point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTarget {
    /// Frame that contains the point.
    pub frame_id: FrameId,
    /// Process that owns that frame. Not a DOM pointer.
    pub process_id: ProcessId,
    /// Point in the frame's viewport.
    pub viewport_x: f32,
    /// Point in the frame's viewport.
    pub viewport_y: f32,
    /// Point in the frame's scrolled content.
    pub content_x: f32,
    /// Point in the frame's scrolled content.
    pub content_y: f32,
}

/// One tab stop. `local_id` is an opaque id from the frame's process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusTarget {
    /// Frame that owns the stop.
    pub frame_id: FrameId,
    /// Process that owns the frame.
    pub process_id: ProcessId,
    /// Opaque focusable id. Zero is the frame itself when it has no locals.
    pub local_id: u32,
}

#[derive(Debug, Clone)]
struct FrameRecord {
    parent: Option<FrameId>,
    process_id: ProcessId,
    cluster: AgentClusterKey,
    box_in_parent: FrameBox,
    scroll_x: f32,
    scroll_y: f32,
    focusables: Vec<u32>,
}

/// OOPIF tree. Coordinates convert across process boundaries; DOM heaps do not.
#[derive(Debug, Clone)]
pub struct FrameTree {
    root: FrameId,
    frames: HashMap<FrameId, FrameRecord>,
    children: HashMap<FrameId, Vec<FrameId>>,
    focused: FocusTarget,
}

impl FrameTree {
    /// Creates a root frame with no scroll and no parent box.
    #[must_use]
    pub fn new(root: FrameId, process_id: ProcessId, cluster: AgentClusterKey) -> Self {
        let focused = FocusTarget {
            frame_id: root,
            process_id,
            local_id: 0,
        };
        let mut frames = HashMap::new();
        frames.insert(
            root,
            FrameRecord {
                parent: None,
                process_id,
                cluster,
                box_in_parent: FrameBox {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                scroll_x: 0.0,
                scroll_y: 0.0,
                focusables: Vec::new(),
            },
        );
        Self {
            root,
            frames,
            children: HashMap::new(),
            focused,
        }
    }

    /// Root frame id.
    #[must_use]
    pub const fn root(&self) -> FrameId {
        self.root
    }

    /// Process that owns `frame`.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when `frame` is unknown.
    pub fn process_id(&self, frame: FrameId) -> Result<ProcessId, FrameError> {
        Ok(self.frame(frame)?.process_id)
    }

    /// Cluster key locked to `frame`.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when `frame` is unknown.
    pub fn cluster(&self, frame: FrameId) -> Result<&AgentClusterKey, FrameError> {
        Ok(&self.frame(frame)?.cluster)
    }

    /// Box of `frame` in its parent's content coordinates.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when `frame` is unknown.
    pub fn frame_box(&self, frame: FrameId) -> Result<FrameBox, FrameError> {
        Ok(self.frame(frame)?.box_in_parent)
    }

    /// Rebinds `frame` to a newly navigated `(process_id, cluster)` document,
    /// detaching any descendant subframes from the superseded document.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when `frame` is unknown.
    pub fn rebind_frame(
        &mut self,
        frame: FrameId,
        process_id: ProcessId,
        cluster: AgentClusterKey,
    ) -> Result<Vec<FrameId>, FrameError> {
        let _ = self.frame(frame)?;
        let detached = self.detach_descendants(frame);
        let record = self.frame_mut(frame)?;
        record.process_id = process_id;
        record.cluster = cluster;
        record.scroll_x = 0.0;
        record.scroll_y = 0.0;
        record.focusables.clear();
        if self.focused.frame_id == frame || detached.contains(&self.focused.frame_id) {
            self.focused = FocusTarget {
                frame_id: frame,
                process_id,
                local_id: 0,
            };
        }
        Ok(detached)
    }

    /// Frames currently owned by `process_id`, ascending.
    #[must_use]
    pub fn frames_for_process(&self, process_id: ProcessId) -> Vec<FrameId> {
        let mut owned: Vec<FrameId> = self
            .frames
            .iter()
            .filter(|(_, record)| record.process_id == process_id)
            .map(|(frame_id, _)| *frame_id)
            .collect();
        owned.sort();
        owned
    }

    /// Replaces `old_process_id` with `new_process_id` across every frame owned
    /// by a crashed renderer without disturbing parent or sibling processes.
    pub fn replace_process(
        &mut self,
        old_process_id: ProcessId,
        new_process_id: ProcessId,
    ) -> Vec<FrameId> {
        let mut updated = Vec::new();
        for (&frame_id, record) in &mut self.frames {
            if record.process_id == old_process_id {
                record.process_id = new_process_id;
                record.focusables.clear();
                updated.push(frame_id);
            }
        }
        updated.sort();
        if self.focused.process_id == old_process_id {
            self.focused.process_id = new_process_id;
            self.focused.local_id = 0;
        }
        updated
    }

    /// Attaches a child frame. The child keeps its own process id.
    ///
    /// # Errors
    /// Returns [`FrameError`] when the parent is missing, the id collides, or
    /// the nest would pass the depth limit.
    pub fn attach_child(
        &mut self,
        parent: FrameId,
        child: FrameId,
        process_id: ProcessId,
        cluster: AgentClusterKey,
        rect: FrameBox,
    ) -> Result<(), FrameError> {
        if self.frames.contains_key(&child) {
            return Err(FrameError::DuplicateFrame);
        }
        let parent_depth = self.depth(parent)?;
        if parent_depth >= MAX_FRAME_DEPTH {
            return Err(FrameError::TooDeep);
        }
        self.frames.insert(
            child,
            FrameRecord {
                parent: Some(parent),
                process_id,
                cluster,
                box_in_parent: rect,
                scroll_x: 0.0,
                scroll_y: 0.0,
                focusables: Vec::new(),
            },
        );
        self.children.entry(parent).or_default().push(child);
        Ok(())
    }

    /// Replaces the opaque focusable ids owned by `frame`.
    ///
    /// An empty list leaves the frame itself as one stop (`local_id` 0).
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when `frame` is unknown.
    pub fn set_focusables(&mut self, frame: FrameId, local_ids: &[u32]) -> Result<(), FrameError> {
        self.frame_mut(frame)?.focusables = local_ids.to_vec();
        Ok(())
    }

    /// Sets the frame's content scroll. Only finite offsets are stored.
    ///
    /// # Errors
    /// Returns [`FrameError`] when the frame is missing or an offset is not finite.
    pub fn set_scroll(&mut self, frame: FrameId, x: f32, y: f32) -> Result<(), FrameError> {
        finite(x, y)?;
        let record = self.frame_mut(frame)?;
        record.scroll_x = x;
        record.scroll_y = y;
        Ok(())
    }

    /// Adds a scroll delta to the frame under the root-viewport point.
    ///
    /// # Errors
    /// Returns [`FrameError`] when the point is not finite or the frame is missing.
    pub fn scroll_at(&mut self, x: f32, y: f32, dx: f32, dy: f32) -> Result<HitTarget, FrameError> {
        finite(dx, dy)?;
        let hit = self.hit_test(x, y)?;
        let record = self.frame_mut(hit.frame_id)?;
        let next_x = record.scroll_x + dx;
        let next_y = record.scroll_y + dy;
        if !next_x.is_finite() || !next_y.is_finite() {
            return Err(FrameError::NonFinite);
        }
        record.scroll_x = next_x;
        record.scroll_y = next_y;
        self.hit_test(x, y)
    }

    /// Hit-tests a root-viewport point down to the deepest child frame.
    ///
    /// # Errors
    /// Returns [`FrameError::NonFinite`] when the point is not finite, or
    /// [`FrameError::TooDeep`] when nesting is corrupt.
    pub fn hit_test(&self, x: f32, y: f32) -> Result<HitTarget, FrameError> {
        finite(x, y)?;
        let mut frame_id = self.root;
        let mut viewport_x = x;
        let mut viewport_y = y;
        for _ in 0..MAX_FRAME_DEPTH {
            let record = self.frame(frame_id)?;
            let process_id = record.process_id;
            let content_x = viewport_x + record.scroll_x;
            let content_y = viewport_y + record.scroll_y;
            let Some(child_id) = self.topmost_child_at(frame_id, content_x, content_y)? else {
                return Ok(HitTarget {
                    frame_id,
                    process_id,
                    viewport_x,
                    viewport_y,
                    content_x,
                    content_y,
                });
            };
            let child_box = self.frame(child_id)?.box_in_parent;
            viewport_x = content_x - child_box.x;
            viewport_y = content_y - child_box.y;
            frame_id = child_id;
        }
        Err(FrameError::TooDeep)
    }

    /// Converts a root-viewport point into `target`'s viewport.
    ///
    /// # Errors
    /// Returns [`FrameError`] when the point is not finite or `target` is missing.
    pub fn viewport_from_root(
        &self,
        target: FrameId,
        x: f32,
        y: f32,
    ) -> Result<FramePoint, FrameError> {
        finite(x, y)?;
        let path = self.path_from_root(target)?;
        let mut point = FramePoint { x, y };
        let mut current = self.root;
        for child in path.into_iter().skip(1) {
            let parent = self.frame(current)?;
            let content_x = point.x + parent.scroll_x;
            let content_y = point.y + parent.scroll_y;
            let child_box = self.frame(child)?.box_in_parent;
            point = FramePoint {
                x: content_x - child_box.x,
                y: content_y - child_box.y,
            };
            current = child;
        }
        if current != target {
            return Err(FrameError::MissingFrame);
        }
        Ok(point)
    }

    /// Converts a point in `target`'s viewport back to the root viewport.
    ///
    /// # Errors
    /// Returns [`FrameError`] when the point is not finite or `target` is missing.
    pub fn viewport_to_root(
        &self,
        target: FrameId,
        x: f32,
        y: f32,
    ) -> Result<FramePoint, FrameError> {
        finite(x, y)?;
        let path = self.path_from_root(target)?;
        let mut point = FramePoint { x, y };
        let mut index = path.len();
        while index > 1 {
            index -= 1;
            let Some(child) = path.get(index).copied() else {
                return Err(FrameError::MissingFrame);
            };
            let Some(parent) = path.get(index - 1).copied() else {
                return Err(FrameError::MissingFrame);
            };
            let parent_scroll_x = self.frame(parent)?.scroll_x;
            let parent_scroll_y = self.frame(parent)?.scroll_y;
            let child_box = self.frame(child)?.box_in_parent;
            point = FramePoint {
                x: point.x + child_box.x - parent_scroll_x,
                y: point.y + child_box.y - parent_scroll_y,
            };
        }
        Ok(point)
    }

    /// The stop that currently has keyboard focus.
    #[must_use]
    pub const fn focused(&self) -> FocusTarget {
        self.focused
    }

    /// Moves focus to the next stop in tree order, crossing process boundaries.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when the tree has no stops.
    pub fn focus_next(&mut self) -> Result<FocusTarget, FrameError> {
        self.move_focus(true)
    }

    /// Moves focus to the previous stop in tree order.
    ///
    /// # Errors
    /// Returns [`FrameError::MissingFrame`] when the tree has no stops.
    pub fn focus_prev(&mut self) -> Result<FocusTarget, FrameError> {
        self.move_focus(false)
    }

    fn move_focus(&mut self, forward: bool) -> Result<FocusTarget, FrameError> {
        let stops = self.stops()?;
        let len = stops.len();
        if len == 0 {
            return Err(FrameError::MissingFrame);
        }
        let current = stops.iter().position(|stop| {
            stop.frame_id == self.focused.frame_id && stop.local_id == self.focused.local_id
        });
        let next = match (current, forward) {
            (Some(index), true) => (index + 1) % len,
            (Some(0) | None, false) => len - 1,
            (Some(index), false) => index - 1,
            (None, true) => 0,
        };
        let Some(target) = stops.get(next).copied() else {
            return Err(FrameError::MissingFrame);
        };
        self.focused = target;
        Ok(target)
    }

    fn stops(&self) -> Result<Vec<FocusTarget>, FrameError> {
        let mut out = Vec::new();
        let mut stack = vec![self.root];
        let mut guard = 0_usize;
        while let Some(id) = stack.pop() {
            guard = guard.saturating_add(1);
            if guard > MAX_FRAME_DEPTH.saturating_mul(64) {
                return Err(FrameError::TooDeep);
            }
            let record = self.frame(id)?;
            if record.focusables.is_empty() {
                out.push(FocusTarget {
                    frame_id: id,
                    process_id: record.process_id,
                    local_id: 0,
                });
            } else {
                for local_id in &record.focusables {
                    out.push(FocusTarget {
                        frame_id: id,
                        process_id: record.process_id,
                        local_id: *local_id,
                    });
                }
            }
            if let Some(children) = self.children.get(&id) {
                for child in children.iter().rev() {
                    stack.push(*child);
                }
            }
        }
        Ok(out)
    }

    fn topmost_child_at(
        &self,
        parent: FrameId,
        x: f32,
        y: f32,
    ) -> Result<Option<FrameId>, FrameError> {
        let Some(children) = self.children.get(&parent) else {
            return Ok(None);
        };
        for child_id in children.iter().rev() {
            if self.frame(*child_id)?.box_in_parent.contains(x, y) {
                return Ok(Some(*child_id));
            }
        }
        Ok(None)
    }

    fn path_from_root(&self, target: FrameId) -> Result<Vec<FrameId>, FrameError> {
        let mut chain = Vec::new();
        let mut cursor = Some(target);
        let mut guard = 0_usize;
        while let Some(id) = cursor {
            guard = guard.saturating_add(1);
            if guard > MAX_FRAME_DEPTH {
                return Err(FrameError::TooDeep);
            }
            let parent = self.frame(id)?.parent;
            chain.push(id);
            cursor = parent;
        }
        chain.reverse();
        if chain.first().copied() != Some(self.root) {
            return Err(FrameError::MissingFrame);
        }
        Ok(chain)
    }

    fn depth(&self, id: FrameId) -> Result<usize, FrameError> {
        Ok(self.path_from_root(id)?.len())
    }

    fn frame(&self, id: FrameId) -> Result<&FrameRecord, FrameError> {
        self.frames.get(&id).ok_or(FrameError::MissingFrame)
    }

    fn frame_mut(&mut self, id: FrameId) -> Result<&mut FrameRecord, FrameError> {
        self.frames.get_mut(&id).ok_or(FrameError::MissingFrame)
    }

    fn detach_descendants(&mut self, parent: FrameId) -> Vec<FrameId> {
        let mut removed = Vec::new();
        let Some(direct) = self.children.remove(&parent) else {
            return removed;
        };
        let mut stack = direct;
        while let Some(id) = stack.pop() {
            if let Some(grandchildren) = self.children.remove(&id) {
                stack.extend(grandchildren);
            }
            if self.frames.remove(&id).is_some() {
                removed.push(id);
            }
        }
        removed.sort();
        removed
    }
}

fn finite(x: f32, y: f32) -> Result<(), FrameError> {
    if x.is_finite() && y.is_finite() {
        Ok(())
    } else {
        Err(FrameError::NonFinite)
    }
}

#[cfg(test)]
mod tests {
    use ae_base::{FrameId, ProcessId, SiteKey, StoragePartitionId};

    use super::{FrameBox, FrameTree};
    use crate::assign::AgentClusterKey;

    fn bits_eq(left: f32, right: f32) -> bool {
        left.to_bits() == right.to_bits()
    }

    fn site_key(host: &str) -> Result<AgentClusterKey, ae_base::SiteKeyError> {
        Ok(AgentClusterKey::Site {
            partition: StoragePartitionId::new(1),
            site: SiteKey::new("https", host)?,
        })
    }

    fn tree() -> Result<FrameTree, Box<dyn std::error::Error>> {
        let mut frames =
            FrameTree::new(FrameId::new(1), ProcessId::new(1), site_key("example.com")?);
        frames.attach_child(
            FrameId::new(1),
            FrameId::new(2),
            ProcessId::new(2),
            site_key("other.test")?,
            FrameBox::new(10.0, 20.0, 100.0, 50.0)?,
        )?;
        frames.attach_child(
            FrameId::new(2),
            FrameId::new(3),
            ProcessId::new(3),
            site_key("nested.example")?,
            FrameBox::new(30.0, 30.0, 10.0, 10.0)?,
        )?;
        Ok(frames)
    }

    #[test]
    fn hit_focus_and_scroll_cross_process_boundaries() -> Result<(), Box<dyn std::error::Error>> {
        let mut frames = tree()?;
        let hit = frames.hit_test(15.0, 25.0)?;
        assert_eq!(hit.process_id, ProcessId::new(2));
        assert_eq!(hit.frame_id, FrameId::new(2));
        assert!(bits_eq(hit.viewport_x, 5.0));
        assert!(bits_eq(hit.viewport_y, 5.0));
        assert!(bits_eq(hit.content_x, 5.0));
        assert!(bits_eq(hit.content_y, 5.0));
        assert_eq!(frames.hit_test(0.0, 0.0)?.process_id, ProcessId::new(1));
        assert_eq!(frames.hit_test(110.0, 25.0)?.process_id, ProcessId::new(1));

        let nested = frames.hit_test(40.0, 50.0)?;
        assert_eq!(nested.frame_id, FrameId::new(3));
        assert_eq!(nested.process_id, ProcessId::new(3));
        assert!(bits_eq(nested.viewport_x, 0.0));
        assert!(bits_eq(nested.viewport_y, 0.0));

        frames.set_scroll(FrameId::new(1), 3.0, 4.0)?;
        let scrolled = frames.hit_test(15.0, 25.0)?;
        assert_eq!(scrolled.process_id, ProcessId::new(2));
        assert!(bits_eq(scrolled.viewport_x, 8.0));
        assert!(bits_eq(scrolled.viewport_y, 9.0));
        assert!(bits_eq(scrolled.content_x, 8.0));
        assert!(bits_eq(scrolled.content_y, 9.0));
        let round = frames.viewport_from_root(FrameId::new(2), 15.0, 25.0)?;
        assert!(bits_eq(round.x, 8.0));
        assert!(bits_eq(round.y, 9.0));
        let back = frames.viewport_to_root(FrameId::new(2), round.x, round.y)?;
        assert!(bits_eq(back.x, 15.0));
        assert!(bits_eq(back.y, 25.0));

        frames.set_focusables(FrameId::new(1), &[7])?;
        frames.set_focusables(FrameId::new(2), &[8])?;
        assert_eq!(frames.focus_next()?.local_id, 7);
        assert_eq!(frames.focus_next()?.process_id, ProcessId::new(2));
        assert_eq!(frames.focus_next()?.process_id, ProcessId::new(3));
        assert_eq!(frames.focus_next()?.local_id, 7);
        assert_eq!(frames.focus_prev()?.process_id, ProcessId::new(3));

        let scrolled_child = frames.scroll_at(15.0, 25.0, 4.0, 1.0)?;
        assert_eq!(scrolled_child.process_id, ProcessId::new(2));
        assert!(bits_eq(scrolled_child.content_x, 12.0));
        assert!(bits_eq(scrolled_child.content_y, 10.0));
        let parent_still = frames.hit_test(0.0, 0.0)?;
        assert_eq!(parent_still.process_id, ProcessId::new(1));
        assert!(bits_eq(parent_still.content_x, 3.0));
        let before = parent_still.content_y;
        assert!(frames.set_scroll(FrameId::new(1), f32::NAN, 0.0).is_err());
        assert!(bits_eq(frames.hit_test(0.0, 0.0)?.content_y, before));
        assert!(FrameBox::new(0.0, 0.0, 0.0, 10.0).is_err());
        Ok(())
    }

    #[test]
    fn replace_process_and_rebind_frame_preserve_survivors()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut frames = tree()?;
        let child_box = frames.frame_box(FrameId::new(2))?;
        assert!(bits_eq(child_box.width(), 100.0));
        assert!(bits_eq(child_box.height(), 50.0));

        frames.set_focusables(FrameId::new(2), &[11])?;
        let focused = frames.focus_next()?;
        assert_eq!(focused.frame_id, FrameId::new(2));
        assert_eq!(focused.process_id, ProcessId::new(2));

        let updated = frames.replace_process(ProcessId::new(2), ProcessId::new(9));
        assert_eq!(updated, vec![FrameId::new(2)]);
        assert_eq!(frames.process_id(FrameId::new(1))?, ProcessId::new(1));
        assert_eq!(frames.process_id(FrameId::new(2))?, ProcessId::new(9));
        assert_eq!(frames.process_id(FrameId::new(3))?, ProcessId::new(3));
        assert_eq!(frames.focused().process_id, ProcessId::new(9));
        assert_eq!(frames.focused().local_id, 0);

        let detached =
            frames.rebind_frame(FrameId::new(1), ProcessId::new(4), site_key("next.test")?)?;
        assert_eq!(detached, vec![FrameId::new(2), FrameId::new(3)]);
        assert!(frames.process_id(FrameId::new(2)).is_err());
        assert_eq!(frames.hit_test(15.0, 25.0)?.process_id, ProcessId::new(4));
        assert_eq!(frames.focused().frame_id, FrameId::new(1));
        assert_eq!(frames.focused().process_id, ProcessId::new(4));
        Ok(())
    }
}
