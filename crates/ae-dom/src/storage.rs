//! Interned DOM atoms and live light-tree element indexes.
//!
//! Spec: WHATWG DOM §4.2.5 (`getElementById`), §4.2.6 (`getElementsByClassName`,
//! `getElementsByTagName`), and §4.9 (element/attribute names and IDs).
//!
//! Shadow trees and detached subtrees are never entered into [`DomIndexes`]:
//! only nodes reachable from the document root through light-DOM parent links
//! have `in_doc_tree[index] == true`. Every bucket uses [`SlotBucket::One`] for
//! the common unique case (zero heap allocation, `O(1)` lookup and removal) and
//! promotes to [`SlotBucket::Many`] (`HashSet<NodeSlot>`) on collisions so
//! removals stay `O(1)` even when thousands of elements share a class, tag, or
//! duplicate ID.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ae_base::NodeSlot;

/// Hard ceiling on interned atoms per document to prevent unbounded retention
/// from adversarial unique names or IDs. Overflow strings use [`InternedStr::Text`].
const MAX_INTERNED_ATOMS: usize = 524_288;
/// Strings longer than this byte length bypass the intern table.
const MAX_ATOM_BYTES: usize = 256;
/// Bit width matching `ae_style::bloom::StyleBloom`.
const BLOOM_BITS: u32 = 128;

/// Compact 32-bit handle for a document-interned string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom(u32);

impl Atom {
    /// Raw numeric identifier of this atom inside its owning document.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Either an interned [`Atom`] or an uninterned [`Arc<str>`] fallback when a
/// string exceeds [`MAX_ATOM_BYTES`] or the intern table reaches capacity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum InternedStr {
    Atom(Atom),
    Text(Arc<str>),
}

impl InternedStr {
    /// Resolves this string against the document's [`AtomInterner`].
    pub(crate) fn as_str<'a>(&'a self, atoms: &'a AtomInterner) -> &'a str {
        match self {
            Self::Atom(atom) => atoms.resolve(*atom).unwrap_or(""),
            Self::Text(text) => text.as_ref(),
        }
    }

    /// Compares against `other` without allocating.
    pub(crate) fn eq_str(&self, atoms: &AtomInterner, other: &str) -> bool {
        self.as_str(atoms) == other
    }
}

/// Per-document string interner for element names, attribute names/namespaces,
/// element IDs, and class tokens.
#[derive(Debug, Default)]
pub(crate) struct AtomInterner {
    strings: Vec<Arc<str>>,
    map: HashMap<Arc<str>, Atom>,
}

impl AtomInterner {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Zero-allocation lookup of an already-interned string.
    pub(crate) fn get(&self, value: &str) -> Option<Atom> {
        self.map.get(value).copied()
    }

    /// Resolves an [`Atom`] to its shared string slice.
    pub(crate) fn resolve(&self, atom: Atom) -> Option<&str> {
        self.strings
            .get(usize::try_from(atom.0).ok()?)
            .map(AsRef::as_ref)
    }

    /// Interns `value` when within size and capacity limits; otherwise returns
    /// an [`InternedStr::Text`] fallback so no name or ID is ever rejected.
    pub(crate) fn intern_or_text(&mut self, value: &str) -> InternedStr {
        if let Some(atom) = self.map.get(value).copied() {
            return InternedStr::Atom(atom);
        }
        if value.len() > MAX_ATOM_BYTES || self.strings.len() >= MAX_INTERNED_ATOMS {
            return InternedStr::Text(Arc::from(value));
        }
        let Ok(id) = u32::try_from(self.strings.len()) else {
            return InternedStr::Text(Arc::from(value));
        };
        let shared: Arc<str> = Arc::from(value);
        let atom = Atom(id);
        self.strings.push(Arc::clone(&shared));
        self.map.insert(shared, atom);
        InternedStr::Atom(atom)
    }
}

/// Order-independent 128-bit Bloom mask matching `ae_style::bloom::StyleBloom::mask_with`.
#[must_use]
pub fn bloom_mask_with(prefix: Option<u8>, key: &str, lowercase: bool) -> u128 {
    let mut h1: u32 = 0x811c_9dc5;
    let mut h2: u32 = 0x0100_0193;
    if let Some(byte) = prefix {
        h1 = (h1 ^ u32::from(byte)).wrapping_mul(0x0100_0193);
        h2 = h2.wrapping_add(u32::from(byte)).wrapping_mul(0x85eb_ca6b);
    }
    for mut byte in key.bytes() {
        if lowercase {
            byte = byte.to_ascii_lowercase();
        }
        h1 = (h1 ^ u32::from(byte)).wrapping_mul(0x0100_0193);
        h2 = h2.wrapping_add(u32::from(byte)).wrapping_mul(0x85eb_ca6b);
    }
    let total_len = key.len().saturating_add(usize::from(prefix.is_some()));
    h1 ^= u32::try_from(total_len)
        .unwrap_or(0)
        .wrapping_mul(0x27d4_eb2f);
    (1_u128 << (h1 % BLOOM_BITS)) | (1_u128 << (h2 % BLOOM_BITS))
}

/// Element bucket storing a single node inline and promoting to a `HashSet` on
/// collision so inserts and removals remain `O(1)`.
#[derive(Debug, Clone)]
pub enum SlotBucket {
    /// Exactly one indexed element (no heap allocation).
    One(NodeSlot),
    /// Two or more indexed elements.
    Many(HashSet<NodeSlot>),
}

impl SlotBucket {
    /// Number of candidate elements in this bucket.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many(set) => set.len(),
        }
    }

    /// Whether this bucket contains zero elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the sole element if `len() == 1`.
    #[must_use]
    pub const fn single(&self) -> Option<NodeSlot> {
        match self {
            Self::One(slot) => Some(*slot),
            Self::Many(_) => None,
        }
    }

    /// Visits every candidate node in arbitrary order.
    pub fn for_each(&self, mut f: impl FnMut(NodeSlot)) {
        match self {
            Self::One(slot) => f(*slot),
            Self::Many(set) => {
                for &slot in set {
                    f(slot);
                }
            }
        }
    }

    fn insert(&mut self, slot: NodeSlot) {
        match self {
            Self::One(existing) if *existing == slot => {}
            Self::One(existing) => {
                let mut set = HashSet::with_capacity(4);
                set.insert(*existing);
                set.insert(slot);
                *self = Self::Many(set);
            }
            Self::Many(set) => {
                set.insert(slot);
            }
        }
    }

    /// Removes `slot`; returns `true` when the bucket becomes empty.
    fn remove(&mut self, slot: NodeSlot) -> bool {
        match self {
            Self::One(existing) => *existing == slot,
            Self::Many(set) => {
                set.remove(&slot);
                let demote = (set.len() == 1)
                    .then(|| set.iter().next().copied())
                    .flatten();
                let empty = set.is_empty();
                if let Some(only) = demote {
                    *self = Self::One(only);
                }
                empty
            }
        }
    }
}

fn insert_keyed<K: Eq + std::hash::Hash>(map: &mut HashMap<K, SlotBucket>, key: K, slot: NodeSlot) {
    if let Some(bucket) = map.get_mut(&key) {
        bucket.insert(slot);
    } else {
        map.insert(key, SlotBucket::One(slot));
    }
}

fn remove_keyed<K: Eq + std::hash::Hash>(
    map: &mut HashMap<K, SlotBucket>,
    key: &K,
    slot: NodeSlot,
) {
    let empty = map.get_mut(key).is_some_and(|bucket| bucket.remove(slot));
    if empty {
        map.remove(key);
    }
}

/// Live light-document-tree element indexes kept synchronized with mutations.
#[derive(Debug, Default)]
pub(crate) struct DomIndexes {
    /// Whether each slot index is currently connected under `Document::root_node`
    /// in the light DOM tree (excluding shadow trees and detached fragments).
    pub(crate) in_doc_tree: Vec<bool>,
    /// Connected elements by interned `id` atom (non-empty values only).
    by_id: HashMap<Atom, SlotBucket>,
    /// Overflow map for IDs that bypassed the interner cap or byte limit.
    overflow_by_id: HashMap<Arc<str>, SlotBucket>,
    /// Connected elements by interned class token.
    by_class: HashMap<Atom, SlotBucket>,
    /// Overflow map for uninterned class tokens.
    overflow_by_class: HashMap<Arc<str>, SlotBucket>,
    /// Connected elements by ASCII-lowercased local-name atom.
    by_tag: HashMap<Atom, SlotBucket>,
    /// Overflow map for uninterned ASCII-lowercased local names.
    overflow_by_tag: HashMap<Arc<str>, SlotBucket>,
}

impl DomIndexes {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn grow(&mut self, index: usize) {
        let target = index.saturating_add(1);
        if self.in_doc_tree.len() < target {
            self.in_doc_tree.resize(target, false);
        }
    }

    pub(crate) fn is_in_doc_tree(&self, index: usize) -> bool {
        self.in_doc_tree.get(index).copied().unwrap_or(false)
    }

    pub(crate) fn set_in_doc_tree(&mut self, index: usize, value: bool) {
        self.grow(index);
        self.in_doc_tree[index] = value;
    }

    pub(crate) fn insert_id(&mut self, id: &InternedStr, slot: NodeSlot) {
        match id {
            InternedStr::Atom(atom) => insert_keyed(&mut self.by_id, *atom, slot),
            InternedStr::Text(text) => {
                insert_keyed(&mut self.overflow_by_id, Arc::clone(text), slot);
            }
        }
    }

    pub(crate) fn remove_id(&mut self, id: &InternedStr, slot: NodeSlot) {
        match id {
            InternedStr::Atom(atom) => remove_keyed(&mut self.by_id, atom, slot),
            InternedStr::Text(text) => remove_keyed(&mut self.overflow_by_id, text, slot),
        }
    }

    pub(crate) fn id_bucket(&self, atoms: &AtomInterner, id: &str) -> Option<&SlotBucket> {
        if id.is_empty() {
            return None;
        }
        if let Some(atom) = atoms.get(id) {
            return self.by_id.get(&atom);
        }
        self.overflow_by_id.get(id)
    }

    pub(crate) fn insert_class(&mut self, class: &InternedStr, slot: NodeSlot) {
        match class {
            InternedStr::Atom(atom) => insert_keyed(&mut self.by_class, *atom, slot),
            InternedStr::Text(text) => {
                insert_keyed(&mut self.overflow_by_class, Arc::clone(text), slot);
            }
        }
    }

    pub(crate) fn remove_class(&mut self, class: &InternedStr, slot: NodeSlot) {
        match class {
            InternedStr::Atom(atom) => remove_keyed(&mut self.by_class, atom, slot),
            InternedStr::Text(text) => remove_keyed(&mut self.overflow_by_class, text, slot),
        }
    }

    pub(crate) fn class_bucket(&self, atoms: &AtomInterner, class: &str) -> Option<&SlotBucket> {
        if class.is_empty() {
            return None;
        }
        if let Some(atom) = atoms.get(class) {
            return self.by_class.get(&atom);
        }
        self.overflow_by_class.get(class)
    }

    pub(crate) fn insert_tag(&mut self, tag_lower: &InternedStr, slot: NodeSlot) {
        match tag_lower {
            InternedStr::Atom(atom) => insert_keyed(&mut self.by_tag, *atom, slot),
            InternedStr::Text(text) => {
                insert_keyed(&mut self.overflow_by_tag, Arc::clone(text), slot);
            }
        }
    }

    pub(crate) fn remove_tag(&mut self, tag_lower: &InternedStr, slot: NodeSlot) {
        match tag_lower {
            InternedStr::Atom(atom) => remove_keyed(&mut self.by_tag, atom, slot),
            InternedStr::Text(text) => remove_keyed(&mut self.overflow_by_tag, text, slot),
        }
    }

    pub(crate) fn tag_bucket(&self, atoms: &AtomInterner, tag_lower: &str) -> Option<&SlotBucket> {
        if let Some(atom) = atoms.get(tag_lower) {
            return self.by_tag.get(&atom);
        }
        self.overflow_by_tag.get(tag_lower)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interner_reuses_atoms_and_overflows_cleanly() {
        let mut atoms = AtomInterner::new();
        let a = atoms.intern_or_text("div");
        let b = atoms.intern_or_text("div");
        assert_eq!(a, b);
        assert!(matches!(a, InternedStr::Atom(_)));
        assert_eq!(a.as_str(&atoms), "div");
        assert!(atoms.get("missing").is_none());

        let long = "x".repeat(MAX_ATOM_BYTES + 1);
        let overflow = atoms.intern_or_text(&long);
        assert!(matches!(overflow, InternedStr::Text(_)));
        assert_eq!(overflow.as_str(&atoms), long);
    }

    #[test]
    fn slot_bucket_promotes_and_demotes_on_collision() {
        let s1 = NodeSlot::new(1, 0);
        let s2 = NodeSlot::new(2, 0);
        let mut bucket = SlotBucket::One(s1);
        assert_eq!(bucket.single(), Some(s1));
        bucket.insert(s1);
        assert_eq!(bucket.len(), 1);
        bucket.insert(s2);
        assert_eq!(bucket.len(), 2);
        assert_eq!(bucket.single(), None);
        assert!(!bucket.remove(s1));
        assert_eq!(bucket.single(), Some(s2));
        assert!(bucket.remove(s2));
    }
}
