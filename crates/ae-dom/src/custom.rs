//! Custom element definition, upgrade, and callback reactions.
//!
//! Spec: WHATWG HTML, custom element definition and upgrade an element.
//! Reactions are queued on the document and run by
//! [`Document::process_custom_element_reactions`]. There is no `CEReactions` stack
//! and no backup queue drained by [`crate`]'s event loop: `ae-dom` does not depend
//! on `ae-runtime`, and the VM cannot observe the element as JavaScript `this`.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::name::valid_custom_element_name;
use crate::types::{CustomElementDefinition, CustomElementState, Reaction, ReactionJob};

impl Document {
    /// Defines `definition` and queues upgrades for undefined in-document matches.
    ///
    /// Detached elements are not candidates. [`Document::create_element`] queues an
    /// upgrade when the definition already exists, including for a detached element.
    ///
    /// Spec: WHATWG HTML, define a custom element. The upgrade reactions are not run
    /// inside this call.
    ///
    /// # Errors
    /// Returns [`DomError::Syntax`] for a name that is not a valid custom element name,
    /// or [`DomError::NotSupported`] when the name is already defined.
    pub fn define(&mut self, definition: CustomElementDefinition) -> Result<(), DomError> {
        if !valid_custom_element_name(&definition.name) {
            return Err(DomError::Syntax);
        }
        if self.definitions_by_name.contains_key(&definition.name) {
            return Err(DomError::NotSupported);
        }
        let identifier = u32::try_from(self.definitions.len()).map_err(|_| DomError::Capacity)?;
        let name = definition.name.clone();
        self.definitions_by_name.insert(name.clone(), identifier);
        self.definitions.push(definition);
        let candidates = self.shadow_descendants(self.root())?;
        for element in candidates {
            let index = self.must(element)?;
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            if self.columns.local_name[index].as_deref() != Some(name.as_str()) {
                continue;
            }
            if self.columns.ce_state[index] != CustomElementState::Undefined {
                continue;
            }
            self.reactions.push_back(ReactionJob::Upgrade { element });
        }
        Ok(())
    }

    /// Drains the reaction queue, including reactions enqueued while draining.
    ///
    /// # Errors
    /// Returns [`DomError`] when an upgrade reads a stale node.
    pub fn process_custom_element_reactions(&mut self) -> Result<(), DomError> {
        let limit = self.columns.kind.len().saturating_mul(8).saturating_add(8);
        let mut steps = 0;
        while let Some(job) = self.reactions.pop_front() {
            steps += 1;
            if steps > limit {
                return Err(DomError::Capacity);
            }
            self.run_reaction(job)?;
        }
        Ok(())
    }

    /// Custom element state of an element.
    ///
    /// # Errors
    /// Returns [`DomError::TypeMismatch`] when `node` is not an element.
    pub fn custom_element_state(&self, node: NodeSlot) -> Result<CustomElementState, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Err(DomError::TypeMismatch);
        }
        Ok(self.columns.ce_state[index])
    }

    /// Reactions that have already run, in order.
    #[must_use]
    pub fn custom_element_reactions(&self) -> &[Reaction] {
        &self.reaction_log
    }

    pub(crate) fn on_inserted(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let descendants = self.inclusive_shadow(node)?;
        for current in descendants {
            if !self.is_connected(current)? {
                continue;
            }
            let index = self.must(current)?;
            if self.columns.kind[index] != NodeKind::Element {
                continue;
            }
            match self.columns.ce_state[index] {
                CustomElementState::Custom => {
                    self.reactions
                        .push_back(ReactionJob::Connected { element: current });
                }
                CustomElementState::Undefined => self.try_upgrade(current)?,
                CustomElementState::Uncustomized
                | CustomElementState::Precustomized
                | CustomElementState::Failed => {}
            }
        }
        self.dialog_inserted(node)?;
        self.details_inserted(node)?;
        self.html_inserted(node)?;
        Ok(())
    }

    pub(crate) fn on_removed(
        &mut self,
        node: NodeSlot,
        parent_connected: bool,
    ) -> Result<(), DomError> {
        self.dialog_removed_subtree(node)?;
        self.html_removed(node)?;
        if !parent_connected {
            return Ok(());
        }
        self.hide_popovers_in_removed_subtree(node)?;
        self.enqueue_disconnected(node)?;
        let descendants = self.shadow_descendants(node)?;
        for descendant in descendants {
            self.enqueue_disconnected(descendant)?;
        }
        Ok(())
    }

    pub(crate) fn note_attribute(
        &mut self,
        element: NodeSlot,
        name: &str,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        let Ok(index) = self.must(element) else {
            return;
        };
        if self.columns.ce_state[index] != CustomElementState::Custom {
            return;
        }
        let Some(identifier) = self.columns.ce_definition[index] else {
            return;
        };
        let Ok(def_index) = usize::try_from(identifier) else {
            return;
        };
        let observes = self.definitions.get(def_index).is_some_and(|definition| {
            definition
                .observed_attributes
                .iter()
                .any(|candidate| candidate == name)
        });
        if !observes {
            return;
        }
        self.reactions.push_back(ReactionJob::AttributeChanged {
            element,
            name: name.to_owned(),
            old_value,
            new_value,
        });
    }

    fn try_upgrade(&mut self, element: NodeSlot) -> Result<(), DomError> {
        let index = self.must(element)?;
        if self.columns.ce_state[index] != CustomElementState::Undefined {
            return Ok(());
        }
        let Some(name) = self.columns.local_name[index].clone() else {
            return Ok(());
        };
        if self.definitions_by_name.contains_key(&name) {
            self.reactions.push_back(ReactionJob::Upgrade { element });
        }
        Ok(())
    }

    fn enqueue_disconnected(&mut self, node: NodeSlot) -> Result<(), DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] == NodeKind::Element
            && self.columns.ce_state[index] == CustomElementState::Custom
        {
            self.reactions
                .push_back(ReactionJob::Disconnected { element: node });
        }
        Ok(())
    }

    fn run_reaction(&mut self, job: ReactionJob) -> Result<(), DomError> {
        match job {
            ReactionJob::Upgrade { element } => self.upgrade(element),
            ReactionJob::Connected { element } => {
                self.reaction_log.push(Reaction::Connected { element });
                Ok(())
            }
            ReactionJob::Disconnected { element } => {
                self.reaction_log.push(Reaction::Disconnected { element });
                Ok(())
            }
            ReactionJob::AttributeChanged {
                element,
                name,
                old_value,
                new_value,
            } => {
                self.reaction_log.push(Reaction::AttributeChanged {
                    element,
                    name,
                    old_value,
                    new_value,
                });
                Ok(())
            }
        }
    }

    /// Spec: WHATWG HTML, upgrade an element. `constructor_throws` models a throw
    /// before the element becomes custom, so no callbacks are enqueued.
    fn upgrade(&mut self, element: NodeSlot) -> Result<(), DomError> {
        let index = self.must(element)?;
        if self.columns.ce_state[index] != CustomElementState::Undefined {
            return Ok(());
        }
        let Some(name) = self.columns.local_name[index].clone() else {
            return Ok(());
        };
        let Some(&identifier) = self.definitions_by_name.get(&name) else {
            return Ok(());
        };
        let def_index = usize::try_from(identifier).map_err(|_| DomError::Capacity)?;
        let throws = self
            .definitions
            .get(def_index)
            .is_some_and(|definition| definition.constructor_throws);
        let observed = self
            .definitions
            .get(def_index)
            .map(|definition| definition.observed_attributes.clone())
            .ok_or(DomError::InvalidNode)?;
        self.columns.ce_definition[index] = Some(identifier);
        self.columns.ce_state[index] = CustomElementState::Precustomized;
        if throws {
            self.columns.ce_state[index] = CustomElementState::Failed;
            self.reaction_log.push(Reaction::Failed { element });
            return Ok(());
        }
        self.columns.ce_state[index] = CustomElementState::Custom;
        self.reaction_log.push(Reaction::Upgraded { element });
        let connected = self.is_connected(element)?;
        for name in observed {
            let current = self.attribute(element, &name)?.map(str::to_owned);
            if let Some(value) = current {
                self.reactions.push_back(ReactionJob::AttributeChanged {
                    element,
                    name,
                    old_value: None,
                    new_value: Some(value),
                });
            }
        }
        if connected {
            self.reactions.push_back(ReactionJob::Connected { element });
        }
        Ok(())
    }
}
