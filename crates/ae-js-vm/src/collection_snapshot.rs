//! What a live collection remembers between two changes of its tree.

use std::collections::HashMap;
use std::sync::Arc;

/// A live collection's members at one DOM tree version.
///
/// Spec: WHATWG DOM §4.8 and §4.9. A live collection reflects the current tree;
/// while the version is unchanged the tree is too, so the members are.
#[derive(Debug)]
pub(crate) struct CollectionSnapshot {
    /// The `DomHost::dom_tree_version` the members were read at.
    pub(crate) version: u64,
    /// Node handles in collection order.
    pub(crate) members: Arc<[u64]>,
    /// Built by the first named read of this version.
    pub(crate) names: Option<Arc<CollectionNames>>,
}

/// The supported property names of an `HTMLCollection` (WHATWG DOM §4.9).
#[derive(Debug, Default)]
pub(crate) struct CollectionNames {
    /// Every name once, in the order the specification lists them.
    pub(crate) ordered: Vec<String>,
    /// The first member with each ID.
    by_id: HashMap<String, u64>,
    /// The first HTML element with each `name` attribute.
    by_name: HashMap<String, u64>,
}

impl CollectionNames {
    /// Adds the ID of `member`. Members are added in collection order, so the
    /// first one with an ID keeps it.
    pub(crate) fn add_id(&mut self, id: String, member: u64) {
        if !id.is_empty() && !self.by_id.contains_key(&id) {
            if !self.by_name.contains_key(&id) {
                self.ordered.push(id.clone());
            }
            self.by_id.insert(id, member);
        }
    }

    /// Adds the `name` attribute of an HTML element `member`.
    pub(crate) fn add_name(&mut self, name: String, member: u64) {
        if !name.is_empty() && !self.by_name.contains_key(&name) {
            if !self.by_id.contains_key(&name) {
                self.ordered.push(name.clone());
            }
            self.by_name.insert(name, member);
        }
    }

    /// The member `name` refers to: a match by ID wins over one by `name`.
    pub(crate) fn get(&self, name: &str) -> Option<u64> {
        self.by_id
            .get(name)
            .or_else(|| self.by_name.get(name))
            .copied()
    }

    /// Bytes owned outside the cell, for the collector's accounting.
    pub(crate) fn external_bytes(&self) -> usize {
        self.ordered
            .iter()
            .map(|name| name.len().saturating_add(size_of::<(String, u64)>()))
            .sum::<usize>()
            .saturating_mul(2)
    }
}
