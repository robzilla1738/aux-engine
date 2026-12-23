//! `contenteditable` editing hosts and text insertion.
//!
//! Spec: WHATWG HTML `contenteditable`. An HTML element is an editing host when
//! its state is true or plaintext-only. Descendants are editable unless a
//! descendant HTML element sets the false state. `designMode` is absent.
//! Plaintext-only insertion writes text and refuses to remove an element.
//! Transient user activation is an embedder flag, consumed by a successful edit.

use ae_base::NodeSlot;
use ae_html::Namespace;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

use super::{is_text, node_length, unit_len};

/// State of the `contenteditable` content attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEditableState {
    /// The element is an editing host.
    True,
    /// The element and its descendants are not editable.
    False,
    /// The element is an editing host and its structure cannot change.
    PlaintextOnly,
    /// Missing or invalid. Editability comes from the parent.
    Inherit,
}

/// How long one activating input lets a page use a gated API, as Chrome does.
const TRANSIENT_ACTIVATION: std::time::Duration = std::time::Duration::from_secs(5);

impl Document {
    /// Records an activating input, or (`false`) consumes the activation.
    ///
    /// Spec: WHATWG HTML §6.4.2, "activation notification".
    pub fn set_user_activation(&mut self, active: bool) {
        self.user_activation = active.then(std::time::Instant::now);
        self.has_been_activated |= active;
    }

    /// Whether transient user activation is currently set.
    #[must_use]
    pub fn has_user_activation(&self) -> bool {
        self.user_activation
            .is_some_and(|at| at.elapsed() < TRANSIENT_ACTIVATION)
    }

    /// Whether an activating input has ever arrived (sticky activation).
    #[must_use]
    pub const fn has_been_activated(&self) -> bool {
        self.has_been_activated
    }

    /// `contenteditable` state of an HTML element.
    ///
    /// The empty string is the true state. Any other unrecognized value is
    /// inherit. Non-HTML elements are inherit.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `element` is stale.
    pub fn content_editable_state(
        &self,
        element: NodeSlot,
    ) -> Result<ContentEditableState, DomError> {
        let index = self.must(element)?;
        if self.columns.kind[index] != NodeKind::Element
            || self.columns.namespace[index] != Some(Namespace::Html)
        {
            return Ok(ContentEditableState::Inherit);
        }
        let Some(value) = self.attribute(element, "contenteditable")? else {
            return Ok(ContentEditableState::Inherit);
        };
        Ok(content_state(value))
    }

    /// Sets `contenteditable`. `inherit` removes the attribute.
    ///
    /// # Errors
    /// Returns [`DomError::Syntax`] when `value` is not `inherit`, `true`,
    /// `false`, or `plaintext-only`, ignoring ASCII case.
    /// Returns [`DomError::TypeMismatch`] when `element` is not an element.
    pub fn set_content_editable(&mut self, element: NodeSlot, value: &str) -> Result<(), DomError> {
        if value.eq_ignore_ascii_case("inherit") {
            return self.remove_attribute(element, "contenteditable");
        }
        let stored = if value.eq_ignore_ascii_case("true") {
            "true"
        } else if value.eq_ignore_ascii_case("plaintext-only") {
            "plaintext-only"
        } else if value.eq_ignore_ascii_case("false") {
            "false"
        } else {
            return Err(DomError::Syntax);
        };
        self.set_attribute(element, "contenteditable", stored)
    }

    /// Whether `element` is an HTML editing host.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `element` is stale.
    pub fn is_editing_host(&self, element: NodeSlot) -> Result<bool, DomError> {
        Ok(matches!(
            self.content_editable_state(element)?,
            ContentEditableState::True | ContentEditableState::PlaintextOnly
        ))
    }

    /// Whether `node` is an editing host or an editable descendant.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `node` is stale or the parent
    /// chain does not terminate.
    pub fn is_editable(&self, node: NodeSlot) -> Result<bool, DomError> {
        self.must(node)?;
        let mut current = Some(node);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(cursor) = current else {
                return Ok(false);
            };
            match self.content_editable_state(cursor)? {
                ContentEditableState::False => return Ok(false),
                ContentEditableState::True | ContentEditableState::PlaintextOnly => {
                    return Ok(true);
                }
                ContentEditableState::Inherit => {}
            }
            let index = self.must(cursor)?;
            current = self.columns.parent[index];
        }
        Err(DomError::InvalidNode)
    }

    /// Nearest inclusive editing host of an editable node.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when `node` is stale.
    pub fn editing_host_of(&self, node: NodeSlot) -> Result<Option<NodeSlot>, DomError> {
        if !self.is_editable(node)? {
            return Ok(None);
        }
        let mut current = Some(node);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(cursor) = current else {
                return Ok(None);
            };
            if self.is_editing_host(cursor)? {
                return Ok(Some(cursor));
            }
            let index = self.must(cursor)?;
            current = self.columns.parent[index];
        }
        Err(DomError::InvalidNode)
    }

    /// Inserts `text` at the selection inside one editing host.
    ///
    /// A non-collapsed selection is deleted first. The caret then sits after the
    /// inserted text. Requires transient user activation, which is consumed.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] without activation, without a
    /// selection, or when the selection is not inside one editing host.
    /// Returns [`DomError::InvalidState`] when a plaintext-only host would lose
    /// an element.
    pub fn insert_text(&mut self, text: &str) -> Result<(), DomError> {
        let _ = self.editing_context()?;
        self.consume_activation()?;
        self.edit_insert_text(text)
    }

    /// Deletes the selection inside one editing host.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] without activation or when the
    /// selection is not editable. A collapsed selection is unchanged.
    pub fn delete_editable_selection(&mut self) -> Result<(), DomError> {
        let (_, state) = self.editing_context()?;
        self.plaintext_structure(state)?;
        self.consume_activation()?;
        self.delete_range_contents()?;
        Ok(())
    }

    pub(crate) fn consume_activation(&mut self) -> Result<(), DomError> {
        if !self.has_user_activation() {
            return Err(DomError::InvalidState);
        }
        self.user_activation = None;
        Ok(())
    }

    pub(crate) fn edit_insert_text(&mut self, text: &str) -> Result<(), DomError> {
        let (_, state) = self.editing_context()?;
        self.plaintext_structure(state)?;
        self.delete_range_contents()?;
        let caret = self.selection.range.ok_or(DomError::NotFound)?;
        self.place_text(caret.start().node, caret.start().offset, text)
    }

    pub(crate) fn editing_context(&self) -> Result<(NodeSlot, ContentEditableState), DomError> {
        let range = self.selection.range.ok_or(DomError::NotFound)?;
        let start = self
            .editing_host_of(range.start().node)?
            .ok_or(DomError::InvalidState)?;
        let end = self
            .editing_host_of(range.end().node)?
            .ok_or(DomError::InvalidState)?;
        if start != end {
            return Err(DomError::InvalidState);
        }
        Ok((start, self.content_editable_state(start)?))
    }

    fn plaintext_structure(&self, state: ContentEditableState) -> Result<(), DomError> {
        if state != ContentEditableState::PlaintextOnly {
            return Ok(());
        }
        let range = self.selection.range.ok_or(DomError::NotFound)?;
        if range.is_collapsed() {
            return Ok(());
        }
        for node in self.contained_roots(range.start(), range.end())? {
            if !is_text(self, node)? {
                return Err(DomError::InvalidState);
            }
        }
        Ok(())
    }

    fn place_text(&mut self, node: NodeSlot, offset: u32, text: &str) -> Result<(), DomError> {
        if text.is_empty() {
            return Ok(());
        }
        if is_text(self, node)? {
            let inserted = unit_len(text)?;
            self.replace_data(node, offset, 0, text)?;
            let caret = offset.checked_add(inserted).ok_or(DomError::Capacity)?;
            return self.set_selection(node, caret, node, caret);
        }
        let length = node_length(self, node)?;
        if offset > length {
            return Err(DomError::IndexSize);
        }
        let created = self.create_text(text)?;
        let children = self.children(node);
        let position = usize::try_from(offset).map_err(|_| DomError::Capacity)?;
        if let Some(reference) = children.get(position).copied() {
            self.insert_before(node, created, reference)?;
        } else {
            self.append_child(node, created)?;
        }
        let end = unit_len(text)?;
        self.set_selection(created, end, created, end)
    }
}

fn content_state(value: &str) -> ContentEditableState {
    if value.is_empty() || value.eq_ignore_ascii_case("true") {
        ContentEditableState::True
    } else if value.eq_ignore_ascii_case("false") {
        ContentEditableState::False
    } else if value.eq_ignore_ascii_case("plaintext-only") {
        ContentEditableState::PlaintextOnly
    } else {
        ContentEditableState::Inherit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_follow_the_attribute_and_false_blocks_a_parent_host() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element("div")?;
        let child = document.create_element("span")?;
        let blocked = document.create_element("b")?;
        let text = document.create_text("ab")?;
        document.append_child(blocked, text)?;
        document.append_child(child, blocked)?;
        document.append_child(host, child)?;
        document.append_child(document.root(), host)?;
        assert_eq!(
            document.content_editable_state(host)?,
            ContentEditableState::Inherit
        );
        assert!(!document.is_editable(text)?);
        document.set_content_editable(host, "TRUE")?;
        assert!(document.is_editing_host(host)?);
        assert!(document.is_editable(text)?);
        document.set_attribute(child, "contenteditable", "")?;
        assert_eq!(
            document.content_editable_state(child)?,
            ContentEditableState::True
        );
        document.set_content_editable(blocked, "false")?;
        assert!(!document.is_editable(text)?);
        assert!(document.is_editable(child)?);
        assert_eq!(
            document.set_content_editable(host, "yes"),
            Err(DomError::Syntax)
        );
        document.set_content_editable(host, "inherit")?;
        assert_eq!(document.attribute(host, "contenteditable")?, None);
        Ok(())
    }

    #[test]
    fn insert_requires_activation_and_plaintext_keeps_elements() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element("div")?;
        let text = document.create_text("ab")?;
        let extra = document.create_element("span")?;
        let extra_text = document.create_text("cd")?;
        document.append_child(extra, extra_text)?;
        document.append_child(host, text)?;
        document.append_child(host, extra)?;
        document.append_child(document.root(), host)?;
        document.set_content_editable(host, "plaintext-only")?;
        document.set_selection(text, 1, text, 1)?;
        assert_eq!(document.insert_text("X"), Err(DomError::InvalidState));
        assert_eq!(document.text(text)?, "ab");
        document.set_user_activation(true);
        document.insert_text("X")?;
        assert_eq!(document.text(text)?, "aXb");
        assert!(!document.has_user_activation());
        let caret = document.selection().range().ok_or(DomError::NotFound)?;
        assert_eq!(caret.start().offset, 2);
        document.set_user_activation(true);
        document.set_selection(host, 0, host, 2)?;
        assert_eq!(
            document.delete_editable_selection(),
            Err(DomError::InvalidState)
        );
        assert!(document.parent(extra)?.is_some());
        assert_eq!(document.text(text)?, "aXb");
        document.set_content_editable(host, "true")?;
        document.set_user_activation(true);
        document.set_selection(host, 0, host, 2)?;
        document.delete_editable_selection()?;
        assert!(document.parent(extra)?.is_none());
        assert!(document.parent(text)?.is_none());
        assert_eq!(document.children(host), []);
        Ok(())
    }
}
