//! IME edit session.
//!
//! Spec: Aux Engine SPEC §18 (native IME bridge). The macOS `AppKit`
//! `NSTextInputClient` binding is absent. This module is the composition state
//! machine: marked text, replacement ranges, and a caret expressed as UTF-16
//! offsets. Caret rectangles are absent because layout belongs to another lane.
//! An offset that would split a supplementary scalar is [`ImeError::IndexSize`].

use crate::DomError;
use crate::editing::{byte_index, slice, unit_len};

/// Failure from an edit-session operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeError {
    /// The code-unit offset is outside the text or splits a scalar.
    IndexSize,
}

impl std::fmt::Display for ImeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexSize => {
                formatter.write_str("IME offset is outside the text or splits a scalar")
            }
        }
    }
}

impl std::error::Error for ImeError {}

/// Inclusive-exclusive UTF-16 range. `start` is not greater than `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CodeUnitRange {
    start: u32,
    end: u32,
}

impl CodeUnitRange {
    /// Range covering `start..end` code units.
    ///
    /// # Errors
    /// Returns [`ImeError::IndexSize`] when `start` is greater than `end`.
    pub const fn new(start: u32, end: u32) -> Result<Self, ImeError> {
        if start > end {
            return Err(ImeError::IndexSize);
        }
        Ok(Self { start, end })
    }

    /// First code unit.
    #[must_use]
    pub const fn start(self) -> u32 {
        self.start
    }

    /// Code unit after the last included unit.
    #[must_use]
    pub const fn end(self) -> u32 {
        self.end
    }
}

/// One composition buffer.
///
/// The `AppKit` `NSTextInputClient` binding is absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompositionSession {
    text: String,
    selection: CodeUnitRange,
    marked: Option<CodeUnitRange>,
}

/// Edit operations shared by a composition session.
///
/// The macOS `AppKit` binding is absent. [`CompositionSession`] is the state machine.
pub trait EditSession {
    /// Replaces `replacement`, otherwise the marked range, otherwise the selection.
    ///
    /// The caret collapses to the end of the inserted text and the mark clears.
    ///
    /// # Errors
    /// Returns [`ImeError::IndexSize`] when a range does not fit the buffer.
    fn insert_text(
        &mut self,
        text: &str,
        replacement: Option<CodeUnitRange>,
    ) -> Result<(), ImeError>;

    /// Replaces a range with marked text.
    ///
    /// `selection` is relative to `text` and is checked before the buffer changes.
    /// Empty `text` ends the composition and collapses the caret at the replacement
    /// start.
    ///
    /// # Errors
    /// Returns [`ImeError::IndexSize`] when `selection` does not fit `text` or the
    /// replacement does not fit the buffer.
    fn set_marked_text(
        &mut self,
        text: &str,
        selection: CodeUnitRange,
        replacement: Option<CodeUnitRange>,
    ) -> Result<(), ImeError>;

    /// Clears the mark and leaves the buffer unchanged.
    fn unmark_text(&mut self);

    /// Whether a mark is active.
    fn has_marked_text(&self) -> bool;

    /// Marked slice, or `None` when there is no mark.
    ///
    /// # Errors
    /// Returns [`ImeError::IndexSize`] when the stored mark no longer fits.
    fn marked_text(&self) -> Result<Option<&str>, ImeError>;

    /// Current selection, collapsed or not.
    fn selected_range(&self) -> CodeUnitRange;

    /// Marked range, if a composition is active.
    fn marked_range(&self) -> Option<CodeUnitRange>;

    /// Copies `range` out of the buffer.
    ///
    /// # Errors
    /// Returns [`ImeError::IndexSize`] when `range` does not fit.
    fn substring(&self, range: CodeUnitRange) -> Result<String, ImeError>;
}

impl EditSession for CompositionSession {
    fn insert_text(
        &mut self,
        text: &str,
        replacement: Option<CodeUnitRange>,
    ) -> Result<(), ImeError> {
        let range = self.replacement_range(replacement)?;
        let inserted = splice(&mut self.text, range, text)?;
        self.marked = None;
        self.selection = CodeUnitRange {
            start: inserted.end,
            end: inserted.end,
        };
        Ok(())
    }

    fn set_marked_text(
        &mut self,
        text: &str,
        selection: CodeUnitRange,
        replacement: Option<CodeUnitRange>,
    ) -> Result<(), ImeError> {
        byte_index(text, selection.start).map_err(|error| unit_error(&error))?;
        byte_index(text, selection.end).map_err(|error| unit_error(&error))?;
        let range = self.replacement_range(replacement)?;
        if text.is_empty() {
            let inserted = splice(&mut self.text, range, "")?;
            self.marked = None;
            self.selection = CodeUnitRange {
                start: inserted.start,
                end: inserted.start,
            };
            return Ok(());
        }
        let inserted = splice(&mut self.text, range, text)?;
        let start = inserted
            .start
            .checked_add(selection.start)
            .ok_or(ImeError::IndexSize)?;
        let end = inserted
            .start
            .checked_add(selection.end)
            .ok_or(ImeError::IndexSize)?;
        self.marked = Some(inserted);
        self.selection = CodeUnitRange { start, end };
        Ok(())
    }

    fn unmark_text(&mut self) {
        self.marked = None;
    }

    fn has_marked_text(&self) -> bool {
        self.marked.is_some()
    }

    fn marked_text(&self) -> Result<Option<&str>, ImeError> {
        let Some(range) = self.marked else {
            return Ok(None);
        };
        Ok(Some(
            slice(&self.text, range.start, range.end).map_err(|error| unit_error(&error))?,
        ))
    }

    fn selected_range(&self) -> CodeUnitRange {
        self.selection
    }

    fn marked_range(&self) -> Option<CodeUnitRange> {
        self.marked
    }

    fn substring(&self, range: CodeUnitRange) -> Result<String, ImeError> {
        Ok(slice(&self.text, range.start, range.end)
            .map_err(|error| unit_error(&error))?
            .to_owned())
    }
}

impl CompositionSession {
    fn replacement_range(
        &self,
        replacement: Option<CodeUnitRange>,
    ) -> Result<CodeUnitRange, ImeError> {
        let range = if let Some(range) = replacement {
            range
        } else if let Some(range) = self.marked {
            range
        } else {
            self.selection
        };
        byte_index(&self.text, range.start).map_err(|error| unit_error(&error))?;
        byte_index(&self.text, range.end).map_err(|error| unit_error(&error))?;
        Ok(range)
    }
}

fn splice(
    buffer: &mut String,
    range: CodeUnitRange,
    replacement: &str,
) -> Result<CodeUnitRange, ImeError> {
    let from = byte_index(buffer, range.start).map_err(|error| unit_error(&error))?;
    let to = byte_index(buffer, range.end).map_err(|error| unit_error(&error))?;
    let prefix = buffer.get(..from).ok_or(ImeError::IndexSize)?;
    let suffix = buffer.get(to..).ok_or(ImeError::IndexSize)?;
    let mut next = String::with_capacity(prefix.len() + replacement.len() + suffix.len());
    next.push_str(prefix);
    next.push_str(replacement);
    next.push_str(suffix);
    let width = unit_len(replacement).map_err(|error| unit_error(&error))?;
    let end = range.start.checked_add(width).ok_or(ImeError::IndexSize)?;
    *buffer = next;
    Ok(CodeUnitRange {
        start: range.start,
        end,
    })
}

fn unit_error(error: &DomError) -> ImeError {
    match error {
        DomError::IndexSize
        | DomError::InvalidNode
        | DomError::InvalidNodeType
        | DomError::TypeMismatch
        | DomError::InvalidCharacter
        | DomError::Namespace
        | DomError::Syntax
        | DomError::HierarchyRequest
        | DomError::NotFound
        | DomError::NotSupported
        | DomError::InvalidState
        | DomError::WrongDocument
        | DomError::Capacity
        | DomError::SlotsExhausted
        | DomError::Poisoned
        | DomError::Bindings(_)
        | DomError::Gc(_) => ImeError::IndexSize,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_rejects_a_split_scalar_and_replaces_marked_text() -> Result<(), ImeError> {
        let mut session = CompositionSession::default();
        session.insert_text("a😀b", None)?;
        assert_eq!(session.text, "a😀b");
        let split = CodeUnitRange::new(2, 2)?;
        assert_eq!(
            session.insert_text("x", Some(split)),
            Err(ImeError::IndexSize)
        );
        assert_eq!(session.text, "a😀b");
        assert!(!session.has_marked_text());

        session.set_marked_text("xy", CodeUnitRange::new(1, 2)?, None)?;
        assert_eq!(session.text, "a😀bxy");
        assert_eq!(session.marked_text()?, Some("xy"));
        assert_eq!(session.selected_range(), CodeUnitRange::new(5, 6)?);
        session.insert_text("Z", None)?;
        assert_eq!(session.text, "a😀bZ");
        assert!(!session.has_marked_text());

        session.set_marked_text("q", CodeUnitRange::new(0, 0)?, None)?;
        session.set_marked_text("", CodeUnitRange::new(0, 0)?, None)?;
        assert!(!session.has_marked_text());
        assert_eq!(session.text, "a😀bZ");

        let mut fresh = CompositionSession::default();
        fresh.insert_text("hello", None)?;
        assert_eq!(
            fresh.set_marked_text("x", CodeUnitRange::new(0, 2)?, None),
            Err(ImeError::IndexSize)
        );
        assert_eq!(fresh.text, "hello");
        fresh.unmark_text();
        assert!(fresh.marked_range().is_none());
        Ok(())
    }

    #[test]
    fn edit_session_trait_inserts_through_a_trait_object() -> Result<(), ImeError> {
        let mut session = CompositionSession::default();
        let edit: &mut dyn EditSession = &mut session;
        edit.insert_text("ok", None)?;
        assert_eq!(edit.substring(CodeUnitRange::new(0, 2)?)?, "ok");
        assert!(!edit.has_marked_text());
        Ok(())
    }
}
