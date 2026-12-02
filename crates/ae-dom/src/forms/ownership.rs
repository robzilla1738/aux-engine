//! Stored HTML form-owner association and its mutation invalidation.
//!
//! Spec: WHATWG HTML §4.10.18.3 (association of controls and forms).

use ae_base::NodeSlot;

use crate::DomError;
use crate::document::{Document, NodeKind};
use crate::editing::preorder;

use super::FormAssociation;

impl Document {
    /// Returns the element's stored form owner, computing the initial association
    /// when it has not yet been materialized.
    ///
    /// Spec: WHATWG HTML §4.10.18.3. The result is stored state, not a live
    /// ancestor lookup.
    ///
    /// # Errors
    /// Returns an error when `element` is not a live node.
    pub fn form_owner(&mut self, element: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        self.must(element)?;
        if !self.controls.associations.contains_key(&element) {
            let owner = self.compute_form_owner(element)?;
            self.controls
                .associations
                .insert(element, FormAssociation { owner });
        }
        Ok(self
            .controls
            .associations
            .get(&element)
            .and_then(|association| association.owner))
    }

    /// Runs HTML's reset-the-form-owner algorithm.
    ///
    /// Spec: WHATWG HTML §4.10.18.3. The parser-inserted flag is always unset in
    /// this DOM implementation because parser-produced nodes are adopted without
    /// a parser association; resetting therefore performs the ordinary explicit
    /// or ancestor association in tree order.
    ///
    /// # Errors
    /// Returns an error when `element` is not a live node.
    pub fn reset_form_owner(&mut self, element: NodeSlot) -> Result<(), DomError> {
        self.must(element)?;
        let new_owner = self.compute_form_owner(element)?;
        let association = self
            .controls
            .associations
            .entry(element)
            .or_insert(FormAssociation { owner: None });
        if association.owner != new_owner {
            association.owner = new_owner;
        }
        Ok(())
    }

    fn compute_form_owner(&self, element: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        let listed = self.is_listed_form_associated(element)?;
        if listed
            && let Some(id) = self.attribute(element, "form")?
            && self.is_connected(element)?
        {
            let root = self.tree_root(element)?;
            for candidate in preorder(self, root)? {
                let index = self.must(candidate)?;
                if self.columns.kind[index] == NodeKind::Element
                    && self.attribute(candidate, "id")? == Some(id)
                {
                    return if self.is_html_form(candidate)? {
                        Ok(Some(candidate))
                    } else {
                        Ok(None)
                    };
                }
            }
            return Ok(None);
        }
        let mut current = self.parent(element)?;
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(ancestor) = current else {
                return Ok(None);
            };
            if self.is_html_form(ancestor)? {
                return Ok(Some(ancestor));
            }
            current = self.parent(ancestor)?;
        }
        Err(DomError::InvalidNode)
    }

    fn element_attribute(&self, node: NodeSlot, name: &str) -> Result<Option<&str>, DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Ok(None);
        }
        self.attribute(node, name)
    }

    pub(crate) fn is_html_form(&self, node: NodeSlot) -> Result<bool, DomError> {
        self.is_html(node, "form")
    }

    /// Whether the element is in HTML's listed form-associated element category.
    ///
    /// Spec: WHATWG HTML §4.10.18.1.
    pub(crate) fn is_listed_form_associated(&self, node: NodeSlot) -> Result<bool, DomError> {
        Ok(self.is_html(node, "input")?
            || self.is_html(node, "textarea")?
            || self.is_html(node, "button")?
            || self.is_html(node, "select")?
            || self.is_html(node, "fieldset")?
            || self.is_html(node, "object")?
            || self.is_html(node, "output")?)
    }

    /// HTML insertion steps for form-associated elements and IDs.
    ///
    /// Spec: WHATWG HTML §4.10.18.3, insertion steps. This resets associations in
    /// the inserted inclusive descendants and then re-resolves external controls
    /// whose `form` attribute names an ID introduced by the inserted subtree.
    pub(crate) fn forms_inserted(&mut self, inserted: NodeSlot) -> Result<(), DomError> {
        let nodes = preorder(self, inserted)?;
        let mut ids = Vec::new();
        for node in nodes.iter().copied() {
            if self.is_listed_form_associated(node)? {
                self.reset_form_owner(node)?;
            }
            if let Some(id) = self.element_attribute(node, "id")? {
                ids.push(id.to_owned());
            }
        }
        if !ids.is_empty() {
            let root = self.tree_root(inserted)?;
            self.reset_owners_with_form_attribute(root, &ids)?;
        }
        Ok(())
    }

    /// HTML removing steps for form owners, form-associated elements, and IDs.
    ///
    /// `old_parent` is the parent captured before removal. Spec: WHATWG HTML
    /// §4.10.18.3, removing steps and form element removing steps.
    pub(crate) fn forms_removed(
        &mut self,
        removed: NodeSlot,
        old_parent: NodeSlot,
    ) -> Result<(), DomError> {
        let removed_nodes = preorder(self, removed)?;
        let mut ids = Vec::new();
        let mut forms = Vec::new();
        for node in removed_nodes.iter().copied() {
            if self.is_listed_form_associated(node)? {
                self.reset_form_owner(node)?;
            }
            if self.is_html_form(node)? {
                forms.push(node);
            }
            if let Some(id) = self.element_attribute(node, "id")? {
                ids.push(id.to_owned());
            }
        }
        if self.must(old_parent).is_err() {
            return Ok(());
        }
        let old_root = self.tree_root(old_parent)?;
        if !ids.is_empty() {
            self.reset_owners_with_form_attribute(old_root, &ids)?;
        }
        if !forms.is_empty() {
            for candidate in preorder(self, old_root)? {
                if !self.is_listed_form_associated(candidate)? {
                    continue;
                }
                let owner = self
                    .controls
                    .associations
                    .get(&candidate)
                    .and_then(|association| association.owner);
                if owner.is_some_and(|owner| forms.contains(&owner)) {
                    self.reset_form_owner(candidate)?;
                }
            }
        }
        Ok(())
    }

    /// HTML attribute-change steps relevant to form ownership.
    ///
    /// Spec: WHATWG HTML §4.10.18.3. Changing `form` resets that element;
    /// changing `id` resets controls whose `form` attribute uses either the old
    /// or new value.
    pub(crate) fn forms_attribute_changed(
        &mut self,
        element: NodeSlot,
        name: &str,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> Result<(), DomError> {
        if name == "form" && self.is_listed_form_associated(element)? {
            self.reset_form_owner(element)?;
        }
        if name != "id" || old_value == new_value {
            return Ok(());
        }
        let mut ids = Vec::new();
        if let Some(value) = old_value {
            ids.push(value.to_owned());
        }
        if let Some(value) = new_value
            && !ids.iter().any(|old| old == value)
        {
            ids.push(value.to_owned());
        }
        if ids.is_empty() {
            return Ok(());
        }
        let root = self.tree_root(element)?;
        self.reset_owners_with_form_attribute(root, &ids)
    }

    fn reset_owners_with_form_attribute(
        &mut self,
        root: NodeSlot,
        ids: &[String],
    ) -> Result<(), DomError> {
        if !self.is_connected(root)? {
            return Ok(());
        }
        for node in preorder(self, root)? {
            if !self.is_listed_form_associated(node)? {
                continue;
            }
            let Some(form) = self.attribute(node, "form")? else {
                continue;
            };
            if ids.iter().any(|id| id == form) {
                self.reset_form_owner(node)?;
            }
        }
        Ok(())
    }
}
