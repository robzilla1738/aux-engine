//! Mutation observer registration and record queues.
//!
//! Spec: WHATWG DOM §4.3.2, queue a mutation record and queue a tree mutation record.
//! Delivery walks inclusive tree ancestors and does not cross a shadow host. The
//! mutation-observer microtask is not queued: this document is not attached to an
//! event-loop environment. [`Document::take_records`] drains the queue.

use ae_base::NodeSlot;

use crate::document::Document;
use crate::error::DomError;
use crate::types::{MutationKind, MutationRecord, ObserveOptions, ObserverId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    observer: u32,
    options: ObserveOptions,
}

impl Document {
    /// Allocates an observer with an empty record queue.
    ///
    /// # Errors
    /// Returns [`DomError::Capacity`] when the identifier does not fit in `u32`.
    pub fn create_observer(&mut self) -> Result<ObserverId, DomError> {
        let identifier =
            u32::try_from(self.observer_queues.len()).map_err(|_| DomError::Capacity)?;
        self.observer_queues.push(std::collections::VecDeque::new());
        Ok(ObserverId(identifier))
    }

    /// Registers `observer` on `target`, replacing an earlier registration of the same pair.
    ///
    /// A present attribute filter forces `attributes` on. `attributeOldValue` without
    /// attributes and without a filter is rejected.
    ///
    /// Spec: WHATWG DOM `MutationObserver.observe`.
    ///
    /// # Errors
    /// Returns [`DomError::NotSupported`] when the options select nothing this DOM records,
    /// or [`DomError::InvalidNode`] for a stale target or observer.
    pub fn observe(
        &mut self,
        observer: ObserverId,
        target: NodeSlot,
        mut options: ObserveOptions,
    ) -> Result<(), DomError> {
        self.observer_queue(observer)?;
        if options.attribute_filter.is_some() {
            options.attributes = true;
        }
        if !options.child_list && !options.attributes && !options.character_data {
            return Err(DomError::NotSupported);
        }
        if options.attribute_old_value && !options.attributes {
            return Err(DomError::NotSupported);
        }
        if options.character_data_old_value && !options.character_data {
            return Err(DomError::NotSupported);
        }
        let index = self.must(target)?;
        if let Some(existing) = self.registrations[index]
            .iter_mut()
            .find(|registration| registration.observer == observer.0)
        {
            existing.options = options;
            return Ok(());
        }
        self.registrations[index].push(Registration {
            observer: observer.0,
            options,
        });
        Ok(())
    }

    /// Removes and returns every record queued for `observer`.
    ///
    /// Spec: WHATWG DOM `takeRecords`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for an unknown observer.
    pub fn take_records(&mut self, observer: ObserverId) -> Result<Vec<MutationRecord>, DomError> {
        let queue = self.observer_queue_mut(observer)?;
        Ok(queue.drain(..).collect())
    }

    /// Stops `observer` from receiving records and empties its queue.
    ///
    /// Spec: WHATWG DOM `MutationObserver.disconnect`: remove every transient
    /// registered observer whose observer is this one, then empty the record
    /// queue. The observer identifier itself stays valid so a later `observe`
    /// call on the same observer reuses this queue slot.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] for an unknown observer.
    pub fn disconnect(&mut self, observer: ObserverId) -> Result<(), DomError> {
        self.observer_queue_mut(observer)?.clear();
        for registrations in &mut self.registrations {
            registrations.retain(|registration| registration.observer != observer.0);
        }
        Ok(())
    }

    pub(crate) fn queue_child_list(
        &mut self,
        target: NodeSlot,
        added: &[NodeSlot],
        removed: &[NodeSlot],
        previous: Option<NodeSlot>,
        next: Option<NodeSlot>,
    ) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        self.queue_record(&MutationRecord {
            kind: MutationKind::ChildList,
            target,
            added: added.to_vec(),
            removed: removed.to_vec(),
            previous_sibling: previous,
            next_sibling: next,
            attribute_name: None,
            attribute_namespace: None,
            old_value: None,
        });
    }

    pub(crate) fn queue_attribute(
        &mut self,
        target: NodeSlot,
        name: &str,
        namespace: Option<&str>,
        old_value: Option<String>,
    ) {
        self.queue_record(&MutationRecord {
            kind: MutationKind::Attributes,
            target,
            added: Vec::new(),
            removed: Vec::new(),
            previous_sibling: None,
            next_sibling: None,
            attribute_name: Some(name.to_owned()),
            attribute_namespace: namespace.map(str::to_owned),
            old_value,
        });
    }

    pub(crate) fn queue_character_data(&mut self, target: NodeSlot, old_value: String) {
        self.queue_record(&MutationRecord {
            kind: MutationKind::CharacterData,
            target,
            added: Vec::new(),
            removed: Vec::new(),
            previous_sibling: None,
            next_sibling: None,
            attribute_name: None,
            attribute_namespace: None,
            old_value: Some(old_value),
        });
    }

    fn queue_record(&mut self, record: &MutationRecord) {
        let Ok(nodes) = self.inclusive_ancestors(record.target) else {
            return;
        };
        let mut interested: Vec<(u32, Option<String>)> = Vec::new();
        for node in nodes {
            let Ok(index) = self.must(node) else {
                continue;
            };
            for registration in &self.registrations[index] {
                if excluded(registration, node == record.target, record) {
                    continue;
                }
                let mapped = mapped_old_value(registration, record);
                if let Some(entry) = interested
                    .iter_mut()
                    .find(|(observer, _)| *observer == registration.observer)
                {
                    if mapped.is_some() {
                        entry.1.clone_from(&mapped);
                    }
                } else {
                    interested.push((registration.observer, mapped));
                }
            }
        }
        for (observer, old_value) in interested {
            let mut queued = record.clone();
            if matches!(
                queued.kind,
                MutationKind::Attributes | MutationKind::CharacterData
            ) {
                queued.old_value = old_value;
            }
            let Ok(slot) = usize::try_from(observer) else {
                continue;
            };
            if let Some(queue) = self.observer_queues.get_mut(slot) {
                queue.push_back(queued);
            }
        }
    }

    fn inclusive_ancestors(&self, node: NodeSlot) -> Result<Vec<NodeSlot>, DomError> {
        let mut nodes = Vec::new();
        let mut current = Some(node);
        let limit = self.columns.kind.len().saturating_add(1);
        while let Some(cursor) = current {
            if nodes.len() > limit {
                return Err(DomError::InvalidNode);
            }
            let index = self.must(cursor)?;
            nodes.push(cursor);
            current = self.columns.parent[index];
        }
        Ok(nodes)
    }

    fn observer_queue(&self, observer: ObserverId) -> Result<(), DomError> {
        let index = usize::try_from(observer.0).map_err(|_| DomError::InvalidNode)?;
        if index >= self.observer_queues.len() {
            return Err(DomError::InvalidNode);
        }
        Ok(())
    }

    fn observer_queue_mut(
        &mut self,
        observer: ObserverId,
    ) -> Result<&mut std::collections::VecDeque<MutationRecord>, DomError> {
        let index = usize::try_from(observer.0).map_err(|_| DomError::InvalidNode)?;
        self.observer_queues
            .get_mut(index)
            .ok_or(DomError::InvalidNode)
    }
}

fn excluded(registration: &Registration, is_target: bool, record: &MutationRecord) -> bool {
    let options = &registration.options;
    if !is_target && !options.subtree {
        return true;
    }
    match record.kind {
        MutationKind::ChildList => !options.child_list,
        MutationKind::Attributes => {
            if !options.attributes {
                return true;
            }
            if let Some(filter) = &options.attribute_filter {
                let name = record.attribute_name.as_deref().unwrap_or("");
                return !filter.iter().any(|candidate| candidate == name);
            }
            false
        }
        MutationKind::CharacterData => !options.character_data,
    }
}

fn mapped_old_value(registration: &Registration, record: &MutationRecord) -> Option<String> {
    let keep = match record.kind {
        MutationKind::Attributes => registration.options.attribute_old_value,
        MutationKind::CharacterData => registration.options.character_data_old_value,
        MutationKind::ChildList => false,
    };
    if keep { record.old_value.clone() } else { None }
}
