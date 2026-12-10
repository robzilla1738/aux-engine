//! Document-owned live range registry and tree-mutation steps.
//!
//! Spec: WHATWG DOM §5.2 (boundary points), §5.6 (live ranges and the live
//! range pre-remove steps), and §4.2.3 (insert and remove range maintenance).

use ae_base::NodeSlot;

use crate::DomError;
use crate::document::{Columns, Document};

use super::{BoundaryPoint, Range, index_of_child};

/// Opaque handle to one document-owned live range.
///
/// The range storage remains in the [`Document`]. Copying this handle copies only
/// the handle; releasing the range invalidates every copy of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveRangeId {
    index: u32,
    generation: u32,
}

impl LiveRangeId {
    /// Packs this handle into one `u64` as `(generation << 32) | index`.
    ///
    /// Embedders that cross a data-only boundary (the JavaScript DOM bridge)
    /// carry the handle as a single integer. A packed value is opaque: only
    /// [`LiveRangeId::unpacked`] may interpret it, and the registry still
    /// generation-checks it, so a forged or stale integer cannot name a live
    /// range. Generations start at 1, so a packed handle is never zero.
    #[must_use]
    pub fn packed(self) -> u64 {
        (u64::from(self.generation) << 32) | u64::from(self.index)
    }

    /// Reverse of [`LiveRangeId::packed`].
    #[must_use]
    pub fn unpacked(raw: u64) -> Self {
        Self {
            index: u32::try_from(raw & u64::from(u32::MAX)).unwrap_or_default(),
            generation: u32::try_from(raw >> 32).unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LiveRangeEntry {
    generation: u32,
    range: Option<Range>,
}

/// Dense generational registry for ranges owned by one document.
#[derive(Debug, Default)]
pub(crate) struct LiveRangeRegistry {
    entries: Vec<LiveRangeEntry>,
    free: Vec<u32>,
}

/// Which document-owned boundary pair a mutating range method writes.
///
/// Spec: WHATWG DOM §5.6. Both a registered live range and the document selection
/// hold boundary points that the tree-mutation steps maintain in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeTarget {
    /// One registered live range.
    Live(LiveRangeId),
    /// The document's single selection.
    Selection,
}

impl LiveRangeRegistry {
    pub(crate) fn insert(&mut self, range: Range) -> Result<LiveRangeId, DomError> {
        if let Some(index) = self.free.pop() {
            let entry_index = usize::try_from(index).map_err(|_| DomError::Capacity)?;
            let entry = self
                .entries
                .get_mut(entry_index)
                .ok_or(DomError::InvalidNode)?;
            if entry.range.is_some() {
                return Err(DomError::InvalidNode);
            }
            entry.range = Some(range);
            return Ok(LiveRangeId {
                index,
                generation: entry.generation,
            });
        }

        let index = u32::try_from(self.entries.len()).map_err(|_| DomError::Capacity)?;
        let generation = 1;
        self.entries.push(LiveRangeEntry {
            generation,
            range: Some(range),
        });
        Ok(LiveRangeId { index, generation })
    }

    fn get(&self, id: LiveRangeId) -> Option<Range> {
        let index = usize::try_from(id.index).ok()?;
        let entry = self.entries.get(index)?;
        if entry.generation != id.generation {
            return None;
        }
        entry.range
    }

    /// Replaces the boundaries stored for a live range.
    ///
    /// Spec: WHATWG DOM §5.6 (the `Range` methods write their own start and end).
    /// A stale or released handle is [`DomError::NotFound`], so a method can never
    /// revive a retired slot.
    fn set(&mut self, id: LiveRangeId, range: Range) -> Result<(), DomError> {
        let index = usize::try_from(id.index).map_err(|_| DomError::Capacity)?;
        let entry = self.entries.get_mut(index).ok_or(DomError::NotFound)?;
        if entry.generation != id.generation || entry.range.is_none() {
            return Err(DomError::NotFound);
        }
        entry.range = Some(range);
        Ok(())
    }

    fn remove(&mut self, id: LiveRangeId) -> bool {
        let Ok(index) = usize::try_from(id.index) else {
            return false;
        };
        let Some(entry) = self.entries.get_mut(index) else {
            return false;
        };
        if entry.generation != id.generation || entry.range.is_none() {
            return false;
        }
        entry.range = None;
        if let Some(next_generation) = entry.generation.checked_add(1) {
            entry.generation = next_generation;
            self.free.push(id.index);
        } else {
            // Never wrap a generation. Retire the slot instead of aliasing a stale handle.
            entry.generation = 0;
        }
        true
    }
}

impl Document {
    /// Creates a document-owned live range with the given boundary points.
    ///
    /// Spec: WHATWG DOM §5.6 (`Range` objects are live ranges). Initial ordering
    /// and UTF-16 validation intentionally remain the existing [`Range::set`]
    /// behavior: reversed points are swapped, and an offset that would split a
    /// supplementary scalar is rejected.
    ///
    /// The returned handle is opaque. Read the current points with
    /// [`Document::range`]; a [`Range`] value returned by that method is a snapshot
    /// and does not itself track later tree mutations.
    ///
    /// # Errors
    /// Returns the same boundary errors as [`Range::set`], or
    /// [`DomError::Capacity`] when the registry cannot allocate another dense slot.
    pub fn create_range(
        &mut self,
        start_node: NodeSlot,
        start_offset: u32,
        end_node: NodeSlot,
        end_offset: u32,
    ) -> Result<LiveRangeId, DomError> {
        let range = Range::set(self, start_node, start_offset, end_node, end_offset)?;
        self.live_ranges.insert(range)
    }

    /// Reads the current boundary points of a registered live range.
    ///
    /// Spec: WHATWG DOM §5.3 (range boundary-point accessors) and §5.6 (live
    /// ranges). The returned [`Range`] is the existing value type: a snapshot of
    /// the live registry entry at the time of this read.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when `id` is unknown or has been released.
    pub fn range(&self, id: LiveRangeId) -> Result<Range, DomError> {
        self.live_ranges.get(id).ok_or(DomError::NotFound)
    }

    /// Releases a registered live range.
    ///
    /// Releasing removes the range from the document's maintenance registry. The
    /// handle is generation-checked, so a stale copy cannot alias a later range
    /// that reuses the same dense slot.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when `id` is unknown or has already been
    /// released.
    pub fn release_range(&mut self, id: LiveRangeId) -> Result<(), DomError> {
        if self.live_ranges.remove(id) {
            return Ok(());
        }
        Err(DomError::NotFound)
    }

    /// Writes boundary points to a registered range or to the selection.
    ///
    /// Spec: WHATWG DOM §5.6. Mutating `Range` methods write their own start and
    /// end; a stale handle is [`DomError::NotFound`].
    pub(crate) fn set_range_target(
        &mut self,
        target: RangeTarget,
        range: Range,
    ) -> Result<(), DomError> {
        match target {
            RangeTarget::Live(id) => self.live_ranges.set(id, range),
            RangeTarget::Selection => {
                self.selection.range = Some(range);
                Ok(())
            }
        }
    }

    /// Applies the split-a-`Text`-node live range steps to every registered range
    /// and the document selection.
    ///
    /// Spec: WHATWG DOM §4.11, split a `Text` node. Points in the original node past
    /// the split offset move to the new node. A boundary on the parent at the index
    /// just after the split node also advances, because the new node was inserted
    /// there. `node` is a `Text` or `Comment` node; both are `CharacterData` (§4.10).
    pub(crate) fn live_range_split_text(
        &mut self,
        node: NodeSlot,
        new_node: NodeSlot,
        offset: u32,
    ) -> Result<(), DomError> {
        let parent_offset = self.split_parent_offset(node)?;
        for entry in &mut self.live_ranges.entries {
            if let Some(range) = &mut entry.range {
                split_range(range, node, new_node, offset, parent_offset)?;
            }
        }
        if let Some(range) = &mut self.selection.range {
            split_range(range, node, new_node, offset, parent_offset)?;
        }
        Ok(())
    }

    /// Moves the live range and selection points of a merged `Text` sibling into
    /// the node that absorbs its data.
    ///
    /// Spec: WHATWG DOM §4.4, `normalize()` steps 6.1–6.4. `target` is the text
    /// node being grown, `current` is the following sibling whose data is
    /// appended, and `target_offset` is the offset at which that data begins in
    /// `target`. A point inside `current` keeps its position inside the
    /// concatenation; a point on the shared parent at `current`'s index is the
    /// boundary immediately before `current`'s data.
    ///
    /// This runs before the sibling is removed, so the ordinary removal steps do
    /// not see any point that still needs the merged position.
    pub(crate) fn live_range_merge_text(
        &mut self,
        target: NodeSlot,
        current: NodeSlot,
        target_offset: u32,
    ) -> Result<(), DomError> {
        let index = self.must(current)?;
        let parent = self.columns.parent[index];
        let removal_index = match parent {
            Some(parent) => Some(index_of_child(self, parent, current)?),
            None => None,
        };
        for entry in &mut self.live_ranges.entries {
            if let Some(range) = &mut entry.range {
                merge_text_range(range, target, current, target_offset, parent, removal_index)?;
            }
        }
        if let Some(range) = &mut self.selection.range {
            merge_text_range(range, target, current, target_offset, parent, removal_index)?;
        }
        Ok(())
    }

    /// The parent and child index of a split node, or `None` when it is detached.
    ///
    /// The index is read after the new node was linked, and insertion after `node`
    /// does not move `node`, so this is still the spec's "index of node".
    fn split_parent_offset(&self, node: NodeSlot) -> Result<Option<(NodeSlot, u32)>, DomError> {
        let index = self.must(node)?;
        let Some(parent) = self.columns.parent[index] else {
            return Ok(None);
        };
        Ok(Some((parent, index_of_child(self, parent, node)?)))
    }

    /// Applies WHATWG insertion maintenance to every registered range and the
    /// document selection.
    ///
    /// Spec: WHATWG DOM §4.2.3, insert steps 5.1–5.2. `child` is the reference
    /// child before insertion and `count` is the number of inserted nodes.
    pub(crate) fn live_range_pre_insert(
        &mut self,
        parent: NodeSlot,
        child: Option<NodeSlot>,
        count: usize,
    ) -> Result<(), DomError> {
        let Some(reference) = child else {
            return Ok(());
        };
        let count = u32::try_from(count).map_err(|_| DomError::Capacity)?;
        let reference_index = index_of_child(self, parent, reference)?;
        self.ensure_insert_offsets_fit(parent, count)?;

        for entry in &mut self.live_ranges.entries {
            if let Some(range) = &mut entry.range {
                update_range_pre_insert(range, parent, reference_index, count)?;
            }
        }
        if let Some(range) = &mut self.selection.range {
            update_range_pre_insert(range, parent, reference_index, count)?;
        }
        Ok(())
    }

    /// Applies WHATWG removal maintenance to every registered range and the
    /// document selection.
    ///
    /// Spec: WHATWG DOM §5.6, live range pre-remove steps. This must run while
    /// `node` is still linked, before the remove algorithm in §4.2.3 unlinks it.
    pub(crate) fn live_range_pre_remove(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let node_index = self.must(node)?;
        let parent = self.columns.parent[node_index].ok_or(DomError::NotFound)?;
        let removal_index = index_of_child(self, parent, node)?;

        let columns = &self.columns;
        for entry in &mut self.live_ranges.entries {
            if let Some(range) = &mut entry.range {
                update_range_pre_remove(columns, range, node, parent, removal_index)?;
            }
        }
        if let Some(range) = &mut self.selection.range {
            update_range_pre_remove(columns, range, node, parent, removal_index)?;
        }
        Ok(())
    }

    fn ensure_insert_offsets_fit(&self, parent: NodeSlot, count: u32) -> Result<(), DomError> {
        let mut largest = 0_u32;
        for entry in &self.live_ranges.entries {
            if let Some(range) = &entry.range {
                note_parent_offset(range, parent, &mut largest);
            }
        }
        if let Some(range) = &self.selection.range {
            note_parent_offset(range, parent, &mut largest);
        }
        largest.checked_add(count).ok_or(DomError::Capacity)?;
        Ok(())
    }

    pub(crate) fn adjust_boundaries_for_replace(
        &mut self,
        node: NodeSlot,
        offset: u32,
        count: u32,
        inserted: u32,
    ) -> Result<(), DomError> {
        for entry in &mut self.live_ranges.entries {
            if let Some(range) = &mut entry.range {
                adjust_replaced_range(range, node, offset, count, inserted)?;
            }
        }
        if let Some(range) = &mut self.selection.range {
            adjust_replaced_range(range, node, offset, count, inserted)?;
        }
        Ok(())
    }
}

fn split_range(
    range: &mut Range,
    node: NodeSlot,
    new_node: NodeSlot,
    offset: u32,
    parent_offset: Option<(NodeSlot, u32)>,
) -> Result<(), DomError> {
    for point in [&mut range.start, &mut range.end] {
        if point.node == node && point.offset > offset {
            point.node = new_node;
            point.offset = point
                .offset
                .checked_sub(offset)
                .ok_or(DomError::IndexSize)?;
        }
        if let Some((parent, index)) = parent_offset
            && point.node == parent
            && point.offset == index.checked_add(1).ok_or(DomError::Capacity)?
        {
            point.offset = point.offset.checked_add(1).ok_or(DomError::Capacity)?;
        }
    }
    Ok(())
}

fn merge_text_range(
    range: &mut Range,
    target: NodeSlot,
    current: NodeSlot,
    target_offset: u32,
    parent: Option<NodeSlot>,
    removal_index: Option<u32>,
) -> Result<(), DomError> {
    merge_text_point(
        &mut range.start,
        target,
        current,
        target_offset,
        parent,
        removal_index,
    )?;
    merge_text_point(
        &mut range.end,
        target,
        current,
        target_offset,
        parent,
        removal_index,
    )?;
    Ok(())
}

fn merge_text_point(
    point: &mut BoundaryPoint,
    target: NodeSlot,
    current: NodeSlot,
    target_offset: u32,
    parent: Option<NodeSlot>,
    removal_index: Option<u32>,
) -> Result<(), DomError> {
    if point.node == current {
        point.node = target;
        point.offset = target_offset
            .checked_add(point.offset)
            .ok_or(DomError::Capacity)?;
        return Ok(());
    }
    if let (Some(parent), Some(index)) = (parent, removal_index)
        && point.node == parent
        && point.offset == index
    {
        point.node = target;
        point.offset = target_offset;
    }
    Ok(())
}

fn note_parent_offset(range: &Range, parent: NodeSlot, largest: &mut u32) {
    for point in [range.start(), range.end()] {
        if point.node == parent {
            *largest = (*largest).max(point.offset);
        }
    }
}

fn update_range_pre_insert(
    range: &mut Range,
    parent: NodeSlot,
    reference_index: u32,
    count: u32,
) -> Result<(), DomError> {
    update_point_pre_insert(&mut range.start, parent, reference_index, count)?;
    update_point_pre_insert(&mut range.end, parent, reference_index, count)?;
    Ok(())
}

fn update_point_pre_insert(
    point: &mut BoundaryPoint,
    parent: NodeSlot,
    reference_index: u32,
    count: u32,
) -> Result<(), DomError> {
    if point.node == parent && point.offset > reference_index {
        point.offset = point.offset.checked_add(count).ok_or(DomError::Capacity)?;
    }
    Ok(())
}

fn update_range_pre_remove(
    columns: &Columns,
    range: &mut Range,
    removed: NodeSlot,
    parent: NodeSlot,
    removal_index: u32,
) -> Result<(), DomError> {
    range.start = point_after_remove(columns, range.start, removed, parent, removal_index)?;
    range.end = point_after_remove(columns, range.end, removed, parent, removal_index)?;
    Ok(())
}

fn point_after_remove(
    columns: &Columns,
    point: BoundaryPoint,
    removed: NodeSlot,
    parent: NodeSlot,
    removal_index: u32,
) -> Result<BoundaryPoint, DomError> {
    if inclusive_descendant(columns, removed, point.node)? {
        return Ok(BoundaryPoint {
            node: parent,
            offset: removal_index,
        });
    }
    if point.node == parent && point.offset > removal_index {
        return Ok(BoundaryPoint {
            node: parent,
            offset: point.offset - 1,
        });
    }
    Ok(point)
}

fn adjust_replaced_range(
    range: &mut Range,
    node: NodeSlot,
    offset: u32,
    count: u32,
    inserted: u32,
) -> Result<(), DomError> {
    adjust_replaced_point(&mut range.start, node, offset, count, inserted)?;
    adjust_replaced_point(&mut range.end, node, offset, count, inserted)?;
    Ok(())
}

fn adjust_replaced_point(
    point: &mut BoundaryPoint,
    node: NodeSlot,
    offset: u32,
    count: u32,
    inserted: u32,
) -> Result<(), DomError> {
    if point.node != node {
        return Ok(());
    }
    let end = offset.checked_add(count).ok_or(DomError::Capacity)?;
    if point.offset > offset && point.offset <= end {
        point.offset = offset;
        return Ok(());
    }
    if point.offset > end {
        point.offset = point
            .offset
            .checked_add(inserted)
            .ok_or(DomError::Capacity)?
            .checked_sub(count)
            .ok_or(DomError::Capacity)?;
    }
    Ok(())
}

fn inclusive_descendant(
    columns: &Columns,
    ancestor: NodeSlot,
    mut node: NodeSlot,
) -> Result<bool, DomError> {
    let limit = columns.kind.len().saturating_add(1);
    for _ in 0..limit {
        if node == ancestor {
            return Ok(true);
        }
        let index = columns.must(node)?;
        let Some(parent) = columns.parent[index] else {
            return Ok(false);
        };
        node = parent;
    }
    Err(DomError::InvalidNode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::CollapseTo;

    #[test]
    fn registered_range_lifecycle_and_utf16_validation() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let text = document.create_text("a😀b")?;

        let id = document.create_range(text, 0, text, 4)?;
        let stored = document.range(id)?;
        assert_eq!(
            stored.start(),
            BoundaryPoint {
                node: text,
                offset: 0
            }
        );
        assert_eq!(
            stored.end(),
            BoundaryPoint {
                node: text,
                offset: 4
            }
        );
        assert_eq!(
            document.create_range(text, 2, text, 3),
            Err(DomError::IndexSize)
        );
        let reversed_id = document.create_range(text, 4, text, 0)?;
        let reversed = document.range(reversed_id)?;
        assert_eq!(reversed.start().offset, 0);
        assert_eq!(reversed.end().offset, 4);
        document.release_range(reversed_id)?;

        document.release_range(id)?;
        assert_eq!(document.range(id), Err(DomError::NotFound));
        assert_eq!(document.release_range(id), Err(DomError::NotFound));

        let reused_slot = document.create_range(text, 0, text, 1)?;
        assert_eq!(reused_slot.index, id.index);
        assert_ne!(reused_slot.generation, id.generation);
        assert_eq!(document.release_range(id), Err(DomError::NotFound));
        document.release_range(reused_slot)?;
        Ok(())
    }

    #[test]
    fn insertion_moves_registered_points_only_after_the_reference_index() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let reference = document.create_text("b")?;
        let third = document.create_text("c")?;
        document.append_child(div, first)?;
        document.append_child(div, reference)?;
        document.append_child(div, third)?;
        document.append_child(document.root(), div)?;

        let mut ids = Vec::new();
        for offset in 0..=3 {
            ids.push(document.create_range(div, offset, div, offset)?);
        }
        let snapshot = document.range(ids[3])?;

        let appended = document.create_text("d")?;
        document.append_child(div, appended)?;
        for (id, expected) in ids.iter().zip([0, 1, 2, 3]) {
            let range = document.range(*id)?;
            assert_eq!(range.start().offset, expected);
            assert_eq!(range.end().offset, expected);
        }

        let inserted = document.create_text("x")?;
        document.insert_before(div, inserted, reference)?;
        for (id, expected) in ids.iter().zip([0, 1, 3, 4]) {
            let range = document.range(*id)?;
            assert_eq!(
                range.start(),
                BoundaryPoint {
                    node: div,
                    offset: expected
                }
            );
            assert_eq!(range.end(), range.start());
        }
        assert_eq!(snapshot.start().offset, 3);
        assert_eq!(document.range(ids[3])?.start().offset, 4);
        Ok(())
    }

    #[test]
    fn removal_adjusts_parent_offsets_around_the_removed_index() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let removed = document.create_text("b")?;
        let third = document.create_text("c")?;
        document.append_child(div, first)?;
        document.append_child(div, removed)?;
        document.append_child(div, third)?;
        document.append_child(document.root(), div)?;

        let mut ids = Vec::new();
        for offset in 0..=3 {
            ids.push(document.create_range(div, offset, div, offset)?);
        }
        document.remove_child(div, removed)?;

        for (id, expected) in ids.iter().zip([0, 1, 1, 2]) {
            let range = document.range(*id)?;
            assert_eq!(
                range.start(),
                BoundaryPoint {
                    node: div,
                    offset: expected
                }
            );
            assert_eq!(range.end(), range.start());
        }
        Ok(())
    }

    #[test]
    fn removal_moves_boundary_points_out_of_nodes_and_descendant_subtrees() -> Result<(), DomError>
    {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let before = document.create_text("pre")?;
        let victim = document.create_text("victim")?;
        let span = document.create_element("span")?;
        let inner = document.create_element("code")?;
        let nested = document.create_text("deep")?;
        let after = document.create_text("after")?;
        document.append_child(inner, nested)?;
        document.append_child(span, inner)?;
        document.append_child(div, before)?;
        document.append_child(div, victim)?;
        document.append_child(div, span)?;
        document.append_child(div, after)?;
        document.append_child(document.root(), div)?;

        let direct = document.create_range(victim, 1, after, 1)?;
        let nested_range = document.create_range(nested, 1, nested, 2)?;
        let mixed = document.create_range(before, 1, nested, 2)?;

        document.remove_child(div, victim)?;
        assert_eq!(
            document.range(direct)?.start(),
            BoundaryPoint {
                node: div,
                offset: 1
            }
        );
        assert_eq!(
            document.range(direct)?.end(),
            BoundaryPoint {
                node: after,
                offset: 1
            }
        );

        document.remove_child(div, span)?;
        let removal_point = BoundaryPoint {
            node: div,
            offset: 1,
        };
        let nested_after = document.range(nested_range)?;
        assert_eq!(nested_after.start(), removal_point);
        assert_eq!(nested_after.end(), removal_point);
        let mixed_after = document.range(mixed)?;
        assert_eq!(
            mixed_after.start(),
            BoundaryPoint {
                node: before,
                offset: 1
            }
        );
        assert_eq!(mixed_after.end(), removal_point);
        Ok(())
    }

    #[test]
    fn reparenting_uses_remove_then_insert_range_steps() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let wrap = document.create_element("main")?;
        let source = document.create_element("section")?;
        let target = document.create_element("aside")?;
        let before = document.create_text("a")?;
        let moving = document.create_element("span")?;
        let moving_text = document.create_text("moving")?;
        let after = document.create_text("c")?;
        let target_before = document.create_text("t0")?;
        let target_reference = document.create_text("t1")?;
        document.append_child(moving, moving_text)?;
        document.append_child(source, before)?;
        document.append_child(source, moving)?;
        document.append_child(source, after)?;
        document.append_child(target, target_before)?;
        document.append_child(target, target_reference)?;
        document.append_child(wrap, source)?;
        document.append_child(wrap, target)?;
        document.append_child(document.root(), wrap)?;

        let id = document.create_range(moving_text, 1, source, 3)?;
        let target_range = document.create_range(target, 1, target, 2)?;
        document.insert_before(target, moving, target_reference)?;

        let range = document.range(id)?;
        assert_eq!(
            range.start(),
            BoundaryPoint {
                node: source,
                offset: 1
            }
        );
        assert_eq!(
            range.end(),
            BoundaryPoint {
                node: source,
                offset: 2
            }
        );
        let target_range = document.range(target_range)?;
        assert_eq!(
            target_range.start(),
            BoundaryPoint {
                node: target,
                offset: 1
            }
        );
        assert_eq!(
            target_range.end(),
            BoundaryPoint {
                node: target,
                offset: 3
            }
        );
        assert_eq!(document.parent(moving)?, Some(target));
        Ok(())
    }

    #[test]
    fn reappending_a_child_still_runs_remove_then_insert_range_steps() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let middle = document.create_text("b")?;
        let last = document.create_text("c")?;
        document.append_child(div, first)?;
        document.append_child(div, middle)?;
        document.append_child(div, last)?;
        document.append_child(document.root(), div)?;

        let mut ids = Vec::new();
        for offset in 0..=3 {
            ids.push(document.create_range(div, offset, div, offset)?);
        }
        document.append_child(div, last)?;

        for (id, expected) in ids.iter().zip([0, 1, 2, 2]) {
            let range = document.range(*id)?;
            assert_eq!(range.start().offset, expected);
            assert_eq!(range.end().offset, expected);
        }
        Ok(())
    }

    #[test]
    fn reinserting_at_the_same_position_still_moves_parent_offsets() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let middle = document.create_text("b")?;
        let last = document.create_text("c")?;
        document.append_child(div, first)?;
        document.append_child(div, middle)?;
        document.append_child(div, last)?;
        document.append_child(document.root(), div)?;

        let mut ids = Vec::new();
        for offset in 0..=3 {
            ids.push(document.create_range(div, offset, div, offset)?);
        }
        // The insertion half first raises offsets after reference index 1; the
        // removal half then lowers offsets after removed index 0.
        document.insert_before(div, first, middle)?;

        for (id, expected) in ids.iter().zip([0, 0, 2, 3]) {
            let range = document.range(*id)?;
            assert_eq!(range.start().offset, expected);
            assert_eq!(range.end().offset, expected);
        }
        Ok(())
    }

    #[test]
    fn fragment_insertion_moves_parent_and_fragment_points() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let reference = document.create_text("b")?;
        document.append_child(div, first)?;
        document.append_child(div, reference)?;
        document.append_child(document.root(), div)?;

        let fragment = document.create_document_fragment()?;
        let inserted_first = document.create_element("em")?;
        let fragment_text = document.create_text("x")?;
        let inserted_second = document.create_text("y")?;
        document.append_child(inserted_first, fragment_text)?;
        document.append_child(fragment, inserted_first)?;
        document.append_child(fragment, inserted_second)?;

        let mut ids = Vec::new();
        for offset in 0..=2 {
            ids.push(document.create_range(div, offset, div, offset)?);
        }
        let inside_fragment = document.create_range(fragment_text, 0, fragment_text, 1)?;
        let fragment_bounds = document.create_range(fragment, 0, fragment, 2)?;

        document.insert_before(div, fragment, reference)?;

        for (id, expected) in ids.iter().zip([0, 1, 4]) {
            let range = document.range(*id)?;
            assert_eq!(
                range.start(),
                BoundaryPoint {
                    node: div,
                    offset: expected
                }
            );
            assert_eq!(range.end(), range.start());
        }
        let fragment_range = document.range(inside_fragment)?;
        assert_eq!(
            fragment_range.start(),
            BoundaryPoint {
                node: fragment,
                offset: 0
            }
        );
        assert_eq!(fragment_range.end(), fragment_range.start());
        let fragment_bounds = document.range(fragment_bounds)?;
        assert_eq!(fragment_bounds.start(), fragment_range.start());
        assert_eq!(fragment_bounds.end(), fragment_range.start());
        assert_eq!(document.first_child(fragment)?, None);
        assert_eq!(document.parent(inserted_first)?, Some(div));
        assert_eq!(document.parent(inserted_second)?, Some(div));
        Ok(())
    }

    #[test]
    fn detached_trees_validate_roots_and_still_update_ranges() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let detached = document.create_element("main")?;
        let first = document.create_text("a")?;
        let reference = document.create_text("b")?;
        document.append_child(detached, first)?;
        document.append_child(detached, reference)?;

        let id = document.create_range(detached, 0, detached, 2)?;
        let inserted = document.create_text("x")?;
        document.insert_before(detached, inserted, reference)?;
        assert_eq!(
            document.range(id)?.end(),
            BoundaryPoint {
                node: detached,
                offset: 3
            }
        );
        document.remove_child(detached, first)?;
        assert_eq!(
            document.range(id)?.end(),
            BoundaryPoint {
                node: detached,
                offset: 2
            }
        );

        let other_tree = document.create_element("aside")?;
        assert_eq!(
            document.create_range(detached, 0, other_tree, 0),
            Err(DomError::WrongDocument)
        );
        assert_eq!(
            document.set_selection(detached, 0, other_tree, 0),
            Err(DomError::WrongDocument)
        );
        Ok(())
    }

    #[test]
    fn selection_points_move_for_append_insert_and_fragment_insertion() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let first = document.create_text("a")?;
        let selected = document.create_text("b")?;
        document.append_child(div, first)?;
        document.append_child(div, selected)?;
        document.append_child(document.root(), div)?;
        document.set_selection(div, 1, div, 2)?;

        let appended = document.create_text("c")?;
        document.append_child(div, appended)?;
        let inserted = document.create_text("x")?;
        document.insert_before(div, inserted, selected)?;

        let fragment = document.create_document_fragment()?;
        let fragment_first = document.create_text("y")?;
        let fragment_second = document.create_text("z")?;
        document.append_child(fragment, fragment_first)?;
        document.append_child(fragment, fragment_second)?;
        document.insert_before(div, fragment, inserted)?;

        let selection = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(
            selection.start(),
            BoundaryPoint {
                node: div,
                offset: 1
            }
        );
        assert_eq!(
            selection.end(),
            BoundaryPoint {
                node: div,
                offset: 5
            }
        );
        assert_eq!(document.extract_selection()?, "yzxb");
        Ok(())
    }

    #[test]
    fn selection_reparent_remove_and_collapse_keep_points_valid() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let wrap = document.create_element("main")?;
        let source = document.create_element("section")?;
        let target = document.create_element("aside")?;
        let before = document.create_text("a")?;
        let moving = document.create_element("span")?;
        let moving_text = document.create_text("moving")?;
        let after = document.create_text("c")?;
        document.append_child(moving, moving_text)?;
        document.append_child(source, before)?;
        document.append_child(source, moving)?;
        document.append_child(source, after)?;
        document.append_child(wrap, source)?;
        document.append_child(wrap, target)?;
        document.append_child(document.root(), wrap)?;

        document.set_selection(moving_text, 1, source, 3)?;
        document.append_child(target, moving)?;
        let moved = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(
            moved.start(),
            BoundaryPoint {
                node: source,
                offset: 1
            }
        );
        assert_eq!(
            moved.end(),
            BoundaryPoint {
                node: source,
                offset: 2
            }
        );
        assert_eq!(document.extract_selection()?, "c");

        document.collapse_selection(CollapseTo::End)?;
        document.remove_child(source, after)?;
        let collapsed = document.selection().range().ok_or(DomError::NotFound)?;
        assert!(collapsed.is_collapsed());
        assert_eq!(
            collapsed.start(),
            BoundaryPoint {
                node: source,
                offset: 1
            }
        );
        assert_eq!(document.extract_selection()?, "");
        Ok(())
    }

    #[test]
    fn collapsed_selection_moves_out_of_a_removed_subtree() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let div = document.create_element("div")?;
        let before = document.create_text("a")?;
        let span = document.create_element("span")?;
        let removed_text = document.create_text("inside")?;
        let after = document.create_text("z")?;
        document.append_child(span, removed_text)?;
        document.append_child(div, before)?;
        document.append_child(div, span)?;
        document.append_child(div, after)?;
        document.append_child(document.root(), div)?;

        document.set_selection(removed_text, 2, removed_text, 2)?;
        document.remove_child(div, span)?;

        let collapsed = document.selection().range().ok_or(DomError::NotFound)?;
        assert!(collapsed.is_collapsed());
        assert_eq!(
            collapsed.start(),
            BoundaryPoint {
                node: div,
                offset: 1
            }
        );
        assert_eq!(collapsed.end(), collapsed.start());
        assert_eq!(document.extract_selection()?, "");
        Ok(())
    }
}
