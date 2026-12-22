//! Shared immutable element attribute storage with interned names, IDs, and class tokens.
//!
//! Spec: WHATWG DOM §4.9 (attributes, `(namespace, local name)` identity, and
//! qualified names). Identical attribute lists share one [`Arc<AttrList>`] via a
//! bounded weak-reference deduplication cache, and old lists are freed as soon
//! as no element holds them (replacing the earlier append-only attribute vector).

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::storage::{AtomInterner, InternedStr, bloom_mask_with};

/// Maximum number of weak deduplication entries retained before sweeping dead ones.
const MAX_SHARED_ATTR_LISTS: usize = 16_384;

/// One stored attribute with interned naming parts and shared value text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AttrEntry {
    pub(crate) name: InternedStr,
    pub(crate) local_name: InternedStr,
    pub(crate) namespace: Option<InternedStr>,
    pub(crate) prefix: Option<InternedStr>,
    pub(crate) value: Arc<str>,
}

impl AttrEntry {
    pub(crate) fn new(
        atoms: &mut AtomInterner,
        namespace: Option<&str>,
        prefix: Option<&str>,
        local_name: &str,
        value: &str,
    ) -> Self {
        let qualified = match prefix {
            Some(p) => atoms.intern_or_text(&format!("{p}:{local_name}")),
            None => atoms.intern_or_text(local_name),
        };
        let local = atoms.intern_or_text(local_name);
        let ns = namespace.map(|uri| atoms.intern_or_text(uri));
        let pfx = prefix.map(|p| atoms.intern_or_text(p));
        Self {
            name: qualified,
            local_name: local,
            namespace: ns,
            prefix: pfx,
            value: Arc::from(value),
        }
    }

    pub(crate) fn snapshot(&self, atoms: &AtomInterner) -> crate::document::AttributeValue {
        crate::document::AttributeValue {
            name: self.name.as_str(atoms).to_owned(),
            local_name: self.local_name.as_str(atoms).to_owned(),
            namespace: self
                .namespace
                .as_ref()
                .map(|ns| ns.as_str(atoms).to_owned()),
            prefix: self.prefix.as_ref().map(|p| p.as_str(atoms).to_owned()),
            value: self.value.to_string(),
        }
    }
}

/// Immutable, shareable attribute list attached to an element.
///
/// Precomputes the element's cached `id` (when non-empty), whitespace-split
/// `class` tokens, and ancestor Bloom bits so selector matching and DOM index
/// maintenance avoid repeated string allocation and scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttrList {
    pub(crate) entries: Arc<[AttrEntry]>,
    pub(crate) id: Option<InternedStr>,
    pub(crate) classes: Arc<[InternedStr]>,
    pub(crate) bloom_bits: u128,
}

impl AttrList {
    fn build(atoms: &mut AtomInterner, entries: Vec<AttrEntry>) -> Self {
        let mut saw_id = false;
        let mut saw_class = false;
        let mut id: Option<InternedStr> = None;
        let mut classes: Vec<InternedStr> = Vec::new();
        let mut bloom_bits: u128 = 0;

        for entry in &entries {
            let is_id = !saw_id && entry.name.eq_str(atoms, "id");
            let is_class = !saw_class && entry.name.eq_str(atoms, "class");
            if is_id {
                saw_id = true;
                if !entry.value.is_empty() {
                    id = Some(atoms.intern_or_text(&entry.value));
                    bloom_bits |= bloom_mask_with(Some(b'#'), &entry.value, false);
                }
            } else if is_class {
                saw_class = true;
                for token in entry.value.split_ascii_whitespace() {
                    classes.push(atoms.intern_or_text(token));
                    bloom_bits |= bloom_mask_with(Some(b'.'), token, false);
                }
            }
        }

        Self {
            entries: Arc::from(entries),
            id,
            classes: Arc::from(classes),
            bloom_bits,
        }
    }

    pub(crate) fn value_by_qualified_name<'a>(
        &'a self,
        atoms: &AtomInterner,
        name: &str,
    ) -> Option<&'a str> {
        self.entries
            .iter()
            .find(|entry| entry.name.eq_str(atoms, name))
            .map(|entry| entry.value.as_ref())
    }

    pub(crate) fn value_by_ns_local<'a>(
        &'a self,
        atoms: &AtomInterner,
        namespace: Option<&str>,
        local_name: &str,
    ) -> Option<&'a str> {
        self.entries
            .iter()
            .find(|entry| {
                entry.namespace.as_ref().map(|ns| ns.as_str(atoms)) == namespace
                    && entry.local_name.eq_str(atoms, local_name)
            })
            .map(|entry| entry.value.as_ref())
    }

    pub(crate) fn value_by_local_name<'a>(
        &'a self,
        atoms: &AtomInterner,
        local_name: &str,
    ) -> Option<&'a str> {
        self.entries
            .iter()
            .find(|entry| entry.local_name.eq_str(atoms, local_name))
            .map(|entry| entry.value.as_ref())
    }

    pub(crate) fn has_class_token(
        &self,
        atoms: &AtomInterner,
        token: &str,
        fold_case: bool,
    ) -> bool {
        if fold_case {
            self.classes
                .iter()
                .any(|c| c.as_str(atoms).eq_ignore_ascii_case(token))
        } else {
            self.classes.iter().any(|c| c.eq_str(atoms, token))
        }
    }
}

/// Bounded weak-reference cache that deduplicates identical [`AttrList`]s.
#[derive(Debug, Default)]
pub(crate) struct AttrStore {
    shared: HashMap<Arc<[AttrEntry]>, Weak<AttrList>>,
}

impl AttrStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns a shared [`Arc<AttrList>`] for `entries`, or `None` when empty.
    pub(crate) fn intern(
        &mut self,
        atoms: &mut AtomInterner,
        entries: Vec<AttrEntry>,
    ) -> Option<Arc<AttrList>> {
        if entries.is_empty() {
            return None;
        }
        let key: Arc<[AttrEntry]> = Arc::from(entries);
        if let Some(existing) = self.shared.get(&key).and_then(Weak::upgrade) {
            return Some(existing);
        }
        if self.shared.len() >= MAX_SHARED_ATTR_LISTS {
            self.shared.retain(|_, weak| weak.strong_count() > 0);
        }
        let list = Arc::new(AttrList::build(atoms, key.as_ref().to_vec()));
        if self.shared.len() < MAX_SHARED_ATTR_LISTS {
            self.shared
                .insert(Arc::clone(&list.entries), Arc::downgrade(&list));
        }
        Some(list)
    }

    /// Number of live weak cache entries (used by sharing tests).
    #[cfg(test)]
    pub(crate) fn cached_count(&self) -> usize {
        self.shared
            .values()
            .filter(|weak| weak.strong_count() > 0)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_attribute_lists_share_one_arc() {
        let mut atoms = AtomInterner::new();
        let mut store = AttrStore::new();
        let e1 = vec![AttrEntry::new(&mut atoms, None, None, "class", "card wide")];
        let e2 = vec![AttrEntry::new(&mut atoms, None, None, "class", "card wide")];
        let a = store.intern(&mut atoms, e1);
        let b = store.intern(&mut atoms, e2);
        assert!(matches!((&a, &b), (Some(x), Some(y)) if Arc::ptr_eq(x, y)));
        assert_eq!(store.cached_count(), 1);
        assert_eq!(a.as_deref().map(|l| l.classes.len()), Some(2));
        drop(a);
        drop(b);
        assert_eq!(store.cached_count(), 0);
    }
}
