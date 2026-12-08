//! HTML drag and drop for an element or a text selection.
//!
//! Spec: WHATWG HTML drag-and-drop. `draggable="false"` cannot start a drag.
//! The missing and invalid states are auto: an `a` with `href`, or an `img`,
//! can start. A drop is accepted only after `dragover` was prevented and the
//! requested operation is allowed. Moving an element node is absent; move is
//! implemented for a text selection, which is cut from its origin.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;

use super::{Range, is_text, preorder};

/// Operation requested for a drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOperation {
    /// Insert the payload and leave the source.
    Copy,
    /// Insert the payload and delete a dragged text selection.
    Move,
}

/// `effectAllowed` values this drag session stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectAllowed {
    /// Permits copy and move. This is the initial value.
    Uninitialized,
    /// No drop operation is allowed.
    None,
    /// Copy only.
    Copy,
    /// Move only.
    Move,
    /// Copy or move.
    CopyMove,
}

/// One drag data store owned by the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DragState {
    source: NodeSlot,
    payload: String,
    origin: Option<Range>,
    allowed: EffectAllowed,
    drop_effect: Option<DragOperation>,
}

impl Document {
    /// Starts a drag from `source` and consumes user activation.
    ///
    /// A non-collapsed selection inside `source` supplies the payload and can
    /// later be moved. Otherwise an `a` contributes its `href`, an `img`
    /// contributes its `alt`, and any other element contributes descendant text.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] without activation, when a drag is
    /// already active, when `source` is disconnected, or when it is not draggable.
    pub fn start_drag(&mut self, source: NodeSlot) -> Result<(), DomError> {
        if self.drag.is_some() || !self.is_connected(source)? {
            return Err(DomError::InvalidState);
        }
        if !self.is_draggable(source)? {
            return Err(DomError::InvalidState);
        }
        let (payload, origin) = self.payload_for(source)?;
        self.consume_activation()?;
        self.drag = Some(DragState {
            source,
            payload,
            origin,
            allowed: EffectAllowed::Uninitialized,
            drop_effect: None,
        });
        Ok(())
    }

    /// Changes `effectAllowed` for the active drag.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when no drag is active.
    pub fn set_effect_allowed(&mut self, allowed: EffectAllowed) -> Result<(), DomError> {
        let drag = self.drag.as_mut().ok_or(DomError::InvalidState)?;
        drag.allowed = allowed;
        drag.drop_effect = None;
        Ok(())
    }

    /// Updates the current drop effect.
    ///
    /// Without `prevented`, the effect is cleared and a later drop fails.
    /// An operation the current `effectAllowed` does not permit is also cleared.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when no drag is active.
    pub fn drag_over(&mut self, operation: DragOperation, prevented: bool) -> Result<(), DomError> {
        let drag = self.drag.as_mut().ok_or(DomError::InvalidState)?;
        if !prevented || !allows(drag.allowed, operation) {
            drag.drop_effect = None;
            return Ok(());
        }
        drag.drop_effect = Some(operation);
        Ok(())
    }

    /// Drops into the current selection when that selection is inside `target`.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when the drop effect is unset, the
    /// selection is outside `target`, or move was requested without a text
    /// selection origin.
    pub fn drop(&mut self, target: NodeSlot) -> Result<(), DomError> {
        let operation = self
            .drag
            .as_ref()
            .and_then(|drag| drag.drop_effect)
            .ok_or(DomError::InvalidState)?;
        self.require_drop_caret(target)?;
        match operation {
            DragOperation::Copy => self.drop_copy(),
            DragOperation::Move => self.drop_move(),
        }
    }

    /// Ends the drag without dropping.
    pub fn cancel_drag(&mut self) {
        self.drag = None;
    }

    /// Source of the active drag.
    #[must_use]
    pub fn drag_source(&self) -> Option<NodeSlot> {
        self.drag.as_ref().map(|drag| drag.source)
    }

    /// Payload of the active drag.
    #[must_use]
    pub fn drag_payload(&self) -> Option<&str> {
        self.drag.as_ref().map(|drag| drag.payload.as_str())
    }

    /// Accepted drop effect, if `dragover` prevented a compatible operation.
    #[must_use]
    pub fn drag_drop_effect(&self) -> Option<DragOperation> {
        self.drag.as_ref().and_then(|drag| drag.drop_effect)
    }

    fn is_draggable(&self, element: NodeSlot) -> Result<bool, DomError> {
        let index = self.must(element)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Ok(false);
        }
        match self.attribute(element, "draggable")? {
            Some(value) if value.is_empty() || value.eq_ignore_ascii_case("true") => Ok(true),
            Some(value) if value.eq_ignore_ascii_case("false") => Ok(false),
            _ => self.auto_draggable(element),
        }
    }

    fn auto_draggable(&self, element: NodeSlot) -> Result<bool, DomError> {
        let name = self.html_local_name(element)?;
        if name == Some("img") {
            return Ok(true);
        }
        if name == Some("a") {
            return Ok(self.attribute(element, "href")?.is_some());
        }
        Ok(false)
    }

    fn payload_for(&self, source: NodeSlot) -> Result<(String, Option<Range>), DomError> {
        if let Some(range) = self.selection_inside(source)? {
            let text = range.extract(self)?;
            return Ok((text, Some(range)));
        }
        if self.html_local_name(source)? == Some("a")
            && let Some(href) = self.attribute(source, "href")?
        {
            return Ok((href.to_owned(), None));
        }
        if self.html_local_name(source)? == Some("img")
            && let Some(alt) = self.attribute(source, "alt")?
        {
            return Ok((alt.to_owned(), None));
        }
        Ok((self.drag_descendant_text(source)?, None))
    }

    fn selection_inside(&self, element: NodeSlot) -> Result<Option<Range>, DomError> {
        let Some(range) = self.selection.range else {
            return Ok(None);
        };
        if range.is_collapsed() {
            return Ok(None);
        }
        if self.inclusive_ancestor(element, range.start().node)?
            && self.inclusive_ancestor(element, range.end().node)?
        {
            return Ok(Some(range));
        }
        Ok(None)
    }

    fn drag_descendant_text(&self, root: NodeSlot) -> Result<String, DomError> {
        let mut text = String::new();
        for node in preorder(self, root)? {
            if is_text(self, node)? {
                text.push_str(self.text(node)?);
            }
        }
        Ok(text)
    }

    fn require_drop_caret(&self, target: NodeSlot) -> Result<(), DomError> {
        let range = self.selection.range.ok_or(DomError::InvalidState)?;
        if self.inclusive_ancestor(target, range.start().node)?
            && self.inclusive_ancestor(target, range.end().node)?
        {
            return Ok(());
        }
        Err(DomError::InvalidState)
    }

    fn drop_copy(&mut self) -> Result<(), DomError> {
        let payload = self
            .drag
            .as_ref()
            .ok_or(DomError::InvalidState)?
            .payload
            .clone();
        self.edit_insert_text(&payload)?;
        self.drag = None;
        Ok(())
    }

    fn drop_move(&mut self) -> Result<(), DomError> {
        let origin = self
            .drag
            .as_ref()
            .and_then(|drag| drag.origin)
            .ok_or(DomError::InvalidState)?;
        let payload = self
            .drag
            .as_ref()
            .ok_or(DomError::InvalidState)?
            .payload
            .clone();
        let caret = self.selection.range.ok_or(DomError::InvalidState)?;
        if strictly_inside(self, origin, caret.start())?
            || strictly_inside(self, origin, caret.end())?
        {
            return Err(DomError::InvalidState);
        }
        let caret_id = self.create_range(
            caret.start().node,
            caret.start().offset,
            caret.end().node,
            caret.end().offset,
        )?;
        self.selection.range = Some(origin);
        self.delete_range_contents()?;
        let tracked = self.range(caret_id)?;
        self.release_range(caret_id)?;
        self.selection.range = Some(tracked);
        self.edit_insert_text(&payload)?;
        self.drag = None;
        Ok(())
    }
}

fn allows(allowed: EffectAllowed, operation: DragOperation) -> bool {
    matches!(
        (allowed, operation),
        (EffectAllowed::Uninitialized | EffectAllowed::CopyMove, _)
            | (EffectAllowed::Copy, DragOperation::Copy)
            | (EffectAllowed::Move, DragOperation::Move)
    )
}

fn strictly_inside(
    document: &Document,
    origin: Range,
    point: super::BoundaryPoint,
) -> Result<bool, DomError> {
    let after_start =
        super::point_order(document, origin.start(), point)? == super::PointOrder::Before;
    let before_end =
        super::point_order(document, point, origin.end())? == super::PointOrder::Before;
    Ok(after_start && before_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_copies_a_link_and_moves_only_a_text_selection() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let source = document.create_element("div")?;
        let from = document.create_text("move-me")?;
        let link = document.create_element("a")?;
        let target = document.create_element("div")?;
        let into = document.create_text("to")?;
        document.set_attribute(link, "href", "https://example.test/item")?;
        let page = document.create_element("div")?;
        document.append_child(source, from)?;
        document.append_child(target, into)?;
        document.append_child(page, source)?;
        document.append_child(page, link)?;
        document.append_child(page, target)?;
        document.append_child(document.root(), page)?;
        document.set_content_editable(source, "true")?;
        document.set_content_editable(target, "true")?;
        assert_eq!(document.start_drag(source), Err(DomError::InvalidState));
        document.set_user_activation(true);
        assert_eq!(document.start_drag(source), Err(DomError::InvalidState));
        document.set_user_activation(true);
        document.start_drag(link)?;
        assert_eq!(document.drag_payload(), Some("https://example.test/item"));
        document.set_selection(into, 2, into, 2)?;
        document.drag_over(DragOperation::Copy, false)?;
        assert_eq!(document.drop(target), Err(DomError::InvalidState));
        document.drag_over(DragOperation::Copy, true)?;
        document.drop(target)?;
        assert_eq!(document.text(into)?, "tohttps://example.test/item");
        assert!(document.drag_source().is_none());

        document.set_selection(from, 0, from, 7)?;
        document.set_attribute(source, "draggable", "true")?;
        document.set_user_activation(true);
        document.start_drag(source)?;
        assert_eq!(document.drag_payload(), Some("move-me"));
        document.set_effect_allowed(EffectAllowed::Move)?;
        document.set_selection(into, 0, into, 0)?;
        document.drag_over(DragOperation::Copy, true)?;
        assert_eq!(document.drag_drop_effect(), None);
        document.drag_over(DragOperation::Move, true)?;
        document.drop(target)?;
        assert_eq!(document.text(from)?, "");
        assert!(document.text(into)?.starts_with("move-me"));
        Ok(())
    }
}
