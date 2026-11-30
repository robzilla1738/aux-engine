use std::fmt;

/// Compact generational handle into Aux Engine's pinned Struct-of-Arrays DOM tables.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeSlot {
    index: u32,
    generation: u32,
}

impl NodeSlot {
    /// Creates a `NodeSlot` from raw components.
    #[must_use]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    /// Dense array index into `SoA` side-tables.
    #[must_use]
    pub const fn index(self) -> usize {
        self.index as usize
    }

    /// Raw 32-bit index.
    #[must_use]
    pub const fn raw_index(self) -> u32 {
        self.index
    }

    /// Generation counter preventing ABA stale-handle reuse after GC sweep.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

impl fmt::Debug for NodeSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeSlot({}@{})", self.index, self.generation)
    }
}

/// Errors produced by `SlotAllocator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError {
    /// No free 32-bit slot indices remain.
    Exhausted,
}

impl fmt::Display for SlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => f.write_str("node slot table exhausted"),
        }
    }
}

impl std::error::Error for SlotError {}

#[derive(Debug, Clone, Copy)]
struct SlotEntry {
    generation: u32,
    occupied: bool,
}

/// Free-list generational allocator backing `SoA` DOM structural tables.
#[derive(Debug, Default)]
pub struct SlotAllocator {
    entries: Vec<SlotEntry>,
    free_list: Vec<u32>,
    live_count: usize,
}

impl SlotAllocator {
    /// Creates an empty slot allocator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            free_list: Vec::new(),
            live_count: 0,
        }
    }

    /// Allocates a fresh `NodeSlot`, reusing freed indices with bumped generations.
    ///
    /// # Errors
    /// Returns [`SlotError::Exhausted`] if `u32::MAX` slots are already allocated.
    pub fn allocate(&mut self) -> Result<NodeSlot, SlotError> {
        if let Some(index) = self.free_list.pop() {
            let entry = &mut self.entries[index as usize];
            entry.occupied = true;
            self.live_count += 1;
            return Ok(NodeSlot::new(index, entry.generation));
        }

        let index = u32::try_from(self.entries.len()).map_err(|_| SlotError::Exhausted)?;
        self.entries.push(SlotEntry {
            generation: 1,
            occupied: true,
        });
        self.live_count += 1;
        Ok(NodeSlot::new(index, 1))
    }

    /// Releases a live `NodeSlot` back to the free-list and bumps its generation.
    /// Returns `true` if the slot was live and released, `false` if already freed or stale.
    pub fn release(&mut self, slot: NodeSlot) -> bool {
        let Some(entry) = self.entries.get_mut(slot.index()) else {
            return false;
        };
        if !entry.occupied || entry.generation != slot.generation {
            return false;
        }
        entry.occupied = false;
        if let Some(next_generation) = entry.generation.checked_add(1) {
            entry.generation = next_generation;
            self.free_list.push(slot.index);
        } else {
            // Never wrap a generation counter. At u32::MAX exhaustion the index is permanently
            // retired rather than exposing stale handles to an ABA collision.
            entry.generation = 0;
        }
        self.live_count -= 1;
        true
    }

    /// Returns `true` if `slot` currently refers to a live allocation.
    #[must_use]
    pub fn is_live(&self, slot: NodeSlot) -> bool {
        self.entries
            .get(slot.index())
            .is_some_and(|entry| entry.occupied && entry.generation == slot.generation)
    }

    /// Number of currently live slots.
    #[must_use]
    pub const fn live_count(&self) -> usize {
        self.live_count
    }

    /// Total capacity allocated across live and recycled slots.
    #[must_use]
    pub fn capacity_slots(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycles_slots_with_incremented_generation() -> Result<(), SlotError> {
        let mut allocator = SlotAllocator::new();
        let first = allocator.allocate()?;
        let second = allocator.allocate()?;
        assert_eq!(allocator.live_count(), 2);
        assert!(allocator.is_live(first));
        assert!(allocator.release(first));
        assert!(!allocator.is_live(first));
        assert!(!allocator.release(first));

        let reused = allocator.allocate()?;
        assert_eq!(reused.raw_index(), first.raw_index());
        assert_ne!(reused.generation(), first.generation());
        assert!(allocator.is_live(reused));
        assert!(allocator.is_live(second));
        assert_eq!(allocator.live_count(), 2);
        Ok(())
    }

    #[test]
    fn exhausted_generation_retires_index_instead_of_wrapping() -> Result<(), SlotError> {
        let mut allocator = SlotAllocator::new();
        let slot = allocator.allocate()?;
        let index = slot.index();
        allocator.entries[index].generation = u32::MAX;
        let max_slot = NodeSlot::new(slot.raw_index(), u32::MAX);
        assert!(allocator.release(max_slot));
        assert!(!allocator.is_live(max_slot));
        assert_eq!(allocator.free_list.len(), 0);
        let next = allocator.allocate()?;
        assert_ne!(next.raw_index(), slot.raw_index());
        Ok(())
    }
}
