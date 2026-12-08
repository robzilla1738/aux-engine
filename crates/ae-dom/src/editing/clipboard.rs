//! Document copy, cut, and paste.
//!
//! The payload lives on the document. It is not the embedder clipboard in
//! `ae-storage` and it is not a system pasteboard. Copy reads the selection.
//! Cut and paste additionally require an editing host and transient activation.

use crate::document::Document;
use crate::error::DomError;

impl Document {
    /// Text written by the last successful copy or cut.
    #[must_use]
    pub fn copied_text(&self) -> &str {
        &self.page_clipboard
    }

    /// Copies the selection into the document payload.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when activation is missing or the
    /// selection string is empty.
    pub fn copy_selection(&mut self) -> Result<String, DomError> {
        let text = self.extract_selection()?;
        if text.is_empty() {
            return Err(DomError::InvalidState);
        }
        self.consume_activation()?;
        text.clone_into(&mut self.page_clipboard);
        Ok(text)
    }

    /// Copies the selection and deletes it from the editing host.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when activation is missing, the
    /// selection is empty, or the selection is not inside one editing host.
    pub fn cut_selection(&mut self) -> Result<String, DomError> {
        let _ = self.editing_context()?;
        let text = self.extract_selection()?;
        if text.is_empty() {
            return Err(DomError::InvalidState);
        }
        self.consume_activation()?;
        text.clone_into(&mut self.page_clipboard);
        self.delete_range_contents()?;
        Ok(text)
    }

    /// Inserts the document payload at the selection.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidState`] when activation is missing, the
    /// payload is empty, or the selection is not inside one editing host.
    pub fn paste_text(&mut self) -> Result<(), DomError> {
        let _ = self.editing_context()?;
        if self.page_clipboard.is_empty() {
            return Err(DomError::InvalidState);
        }
        let text = self.page_clipboard.clone();
        self.consume_activation()?;
        self.edit_insert_text(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_cut_and_paste_use_the_selection_not_a_fixed_payload() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let host = document.create_element("div")?;
        let source = document.create_text("alpha")?;
        let target = document.create_text("z")?;
        document.append_child(host, source)?;
        document.append_child(host, target)?;
        document.append_child(document.root(), host)?;
        document.set_content_editable(host, "true")?;
        document.set_selection(source, 0, source, 5)?;
        assert_eq!(document.copy_selection(), Err(DomError::InvalidState));
        assert_eq!(document.copied_text(), "");
        document.set_user_activation(true);
        assert_eq!(document.copy_selection()?, "alpha");
        assert_eq!(document.text(source)?, "alpha");
        document.set_user_activation(true);
        assert_eq!(document.cut_selection()?, "alpha");
        assert_eq!(document.text(source)?, "");
        assert_eq!(document.copied_text(), "alpha");
        document.set_selection(target, 1, target, 1)?;
        assert_eq!(document.paste_text(), Err(DomError::InvalidState));
        document.set_user_activation(true);
        document.paste_text()?;
        assert_eq!(document.text(target)?, "zalpha");
        Ok(())
    }
}
