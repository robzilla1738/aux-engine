//! Editable form-control caret, selection, and marked-text (IME) composition
//! state built over [`ae_dom::CompositionSession`] and [`ae_dom::EditSession`].
//!
//! Spec: WHATWG HTML §4.10.5.5 (text field editing), Aux Engine SPEC §18 (IME
//! composition session), and secure password-field clipboard isolation.

use ae_dom::{CodeUnitRange, CompositionSession, EditSession};

/// Direction for keyboard caret movement inside a focused text control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaretMove {
    /// Move one scalar left.
    Left,
    /// Move one scalar right.
    Right,
    /// Move to start of control text (`Home` / `Cmd+Left`).
    Home,
    /// Move to end of control text (`End` / `Cmd+Right`).
    End,
}

/// Active editing session for one focused `<input>` or `<textarea>` control.
#[derive(Debug, Clone, Default)]
pub(super) struct ControlEditSession {
    text: String,
    caret: usize,
    anchor: Option<usize>,
    composition: CompositionSession,
}

impl ControlEditSession {
    /// Synchronizes the edit buffer with the DOM control value when the DOM
    /// value changed externally (for example via script or initial focus).
    pub(super) fn sync_with_dom(&mut self, dom_value: &str) {
        if self.text != dom_value {
            dom_value.clone_into(&mut self.text);
            self.caret = self.text.chars().count();
            self.anchor = None;
            self.rebuild_composition();
        }
    }

    /// Current text value after edits or active marked-text composition.
    #[must_use]
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// Whether an active marked-text (IME) composition range exists.
    #[must_use]
    pub(super) fn has_marked_text(&self) -> bool {
        self.composition.has_marked_text()
    }

    /// Ordered `(start_char, end_char)` when a non-empty selection exists.
    #[must_use]
    pub(super) fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            None
        } else {
            Some((anchor.min(self.caret), anchor.max(self.caret)))
        }
    }

    /// Selected substring, if a non-empty selection is active.
    #[must_use]
    pub(super) fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        Some(self.text.chars().skip(start).take(end - start).collect())
    }

    /// Selects the entire control value (`Cmd+A` or double-click).
    pub(super) fn select_all(&mut self) {
        self.composition.unmark_text();
        let len = self.text.chars().count();
        self.anchor = Some(0);
        self.caret = len;
    }

    /// Clears any non-collapsed selection while keeping the caret position.
    pub(super) fn clear_selection(&mut self) -> bool {
        let had = self.selection_range().is_some();
        self.anchor = None;
        had
    }

    /// Inserts `inserted` at caret, replacing any active selection or marked range.
    pub(super) fn insert_text(&mut self, inserted: &str) -> &str {
        self.replace_marked_or_selection(inserted);
        &self.text
    }

    /// Deletes the active selection or the scalar immediately before the caret.
    pub(super) fn backspace(&mut self) -> &str {
        if self.cancel_marked_text() || self.delete_selection() {
            return &self.text;
        }
        if self.caret > 0 {
            let prev = self.caret - 1;
            let b0 = char_to_byte(&self.text, prev);
            let b1 = char_to_byte(&self.text, self.caret);
            self.text.replace_range(b0..b1, "");
            self.caret = prev;
            self.anchor = None;
            self.rebuild_composition();
        }
        &self.text
    }

    /// Deletes the active selection or the scalar immediately after the caret.
    pub(super) fn delete_forward(&mut self) -> &str {
        if self.cancel_marked_text() || self.delete_selection() {
            return &self.text;
        }
        let len = self.text.chars().count();
        if self.caret < len {
            let b0 = char_to_byte(&self.text, self.caret);
            let b1 = char_to_byte(&self.text, self.caret + 1);
            self.text.replace_range(b0..b1, "");
            self.anchor = None;
            self.rebuild_composition();
        }
        &self.text
    }

    /// Cuts the selected range (or entire buffer when no range is selected)
    /// and returns the cut string.
    pub(super) fn cut_selection_or_all(&mut self) -> String {
        if self.selection_range().is_none() && !self.text.is_empty() {
            self.select_all();
        }
        let cut = self.selected_text().unwrap_or_default();
        if !cut.is_empty() {
            let _ = self.delete_selection();
        }
        cut
    }

    /// Moves the caret, optionally extending the selection anchor (`Shift`).
    pub(super) fn move_caret(&mut self, dir: CaretMove, extend: bool) {
        self.composition.unmark_text();
        let len = self.text.chars().count();
        match dir {
            CaretMove::Left => {
                if !extend && let Some((start, _)) = self.selection_range() {
                    self.caret = start;
                    self.anchor = None;
                    return;
                }
                if extend && self.anchor.is_none() {
                    self.anchor = Some(self.caret);
                }
                self.caret = self.caret.saturating_sub(1);
            }
            CaretMove::Right => {
                if !extend && let Some((_, end)) = self.selection_range() {
                    self.caret = end;
                    self.anchor = None;
                    return;
                }
                if extend && self.anchor.is_none() {
                    self.anchor = Some(self.caret);
                }
                self.caret = (self.caret + 1).min(len);
            }
            CaretMove::Home => {
                if extend && self.anchor.is_none() {
                    self.anchor = Some(self.caret);
                }
                self.caret = 0;
            }
            CaretMove::End => {
                if extend && self.anchor.is_none() {
                    self.anchor = Some(self.caret);
                }
                self.caret = len;
            }
        }
        if !extend {
            self.anchor = None;
        }
    }

    /// Updates or starts marked-text (IME) composition via `ae_dom::CompositionSession`.
    pub(super) fn set_marked_text(&mut self, marked: &str, selection_utf16: (u32, u32)) -> &str {
        let replacement = self.active_replacement_u16();
        let marked_u16_len = u32::try_from(marked.encode_utf16().count()).unwrap_or(u32::MAX);
        let sel_start = selection_utf16.0.min(marked_u16_len);
        let sel_end = selection_utf16.1.clamp(sel_start, marked_u16_len);
        let sel_range =
            CodeUnitRange::new(sel_start, sel_end).unwrap_or_else(|_| CodeUnitRange::default());
        if self
            .composition
            .set_marked_text(marked, sel_range, replacement)
            .is_ok()
            && let Some(full) = composition_full_text(&self.composition)
        {
            self.text = full;
            let end_u16 = self.composition.selected_range().end();
            self.caret = utf16_to_char(&self.text, end_u16);
            self.anchor = None;
        }
        &self.text
    }

    /// Commits active marked-text composition with `committed` (or keeps the
    /// currently marked text when `committed` is `None`).
    pub(super) fn commit_marked_text(&mut self, committed: Option<&str>) -> &str {
        if let Some(text) = committed {
            self.replace_marked_or_selection(text);
        } else if let Some(marked) = self.composition.marked_range() {
            self.composition.unmark_text();
            self.caret = utf16_to_char(&self.text, marked.end());
            self.anchor = None;
        }
        &self.text
    }

    /// Cancels any active marked-text composition, removing the uncommitted slice.
    pub(super) fn cancel_marked_text(&mut self) -> bool {
        if !self.composition.has_marked_text() {
            return false;
        }
        let empty = CodeUnitRange::default();
        if self.composition.set_marked_text("", empty, None).is_ok()
            && let Some(full) = composition_full_text(&self.composition)
        {
            self.text = full;
            let pos = self.composition.selected_range().start();
            self.caret = utf16_to_char(&self.text, pos);
            self.anchor = None;
            return true;
        }
        false
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            return false;
        };
        let b0 = char_to_byte(&self.text, start);
        let b1 = char_to_byte(&self.text, end);
        self.text.replace_range(b0..b1, "");
        self.caret = start;
        self.anchor = None;
        self.rebuild_composition();
        true
    }

    fn replace_marked_or_selection(&mut self, inserted: &str) {
        let replacement = self.active_replacement_u16();
        if self.composition.insert_text(inserted, replacement).is_ok()
            && let Some(full) = composition_full_text(&self.composition)
        {
            self.text = full;
            let pos = self.composition.selected_range().end();
            self.caret = utf16_to_char(&self.text, pos);
            self.anchor = None;
            return;
        }
        let _ = self.delete_selection();
        let byte_idx = char_to_byte(&self.text, self.caret);
        self.text.insert_str(byte_idx, inserted);
        self.caret = self.caret.saturating_add(inserted.chars().count());
        self.anchor = None;
        self.rebuild_composition();
    }

    fn active_replacement_u16(&self) -> Option<CodeUnitRange> {
        if let Some(marked) = self.composition.marked_range() {
            return Some(marked);
        }
        if let Some((start, end)) = self.selection_range() {
            let s = char_to_utf16(&self.text, start);
            let e = char_to_utf16(&self.text, end);
            return CodeUnitRange::new(s, e).ok();
        }
        let c = char_to_utf16(&self.text, self.caret);
        CodeUnitRange::new(c, c).ok()
    }

    fn rebuild_composition(&mut self) {
        let mut session = CompositionSession::default();
        let _ = session.insert_text(&self.text, None);
        self.composition = session;
    }
}

fn composition_full_text(session: &CompositionSession) -> Option<String> {
    // Walk to the end by checking the stored text via selected/marked or
    // extracting from 0 up to exact UTF-16 length.
    let mut hi = session.selected_range().end();
    if let Some(marked) = session.marked_range() {
        hi = hi.max(marked.end());
    }
    // Expand `hi` exponentially until `substring` fails, then binary search.
    let mut step = 1_u32;
    while CodeUnitRange::new(0, hi.saturating_add(step))
        .ok()
        .and_then(|r| session.substring(r).ok())
        .is_some()
    {
        hi = hi.saturating_add(step);
        step = step.saturating_mul(2).max(1);
    }
    let mut lo = hi;
    let mut bound = hi.saturating_add(step);
    while lo < bound {
        let mid = lo + (bound - lo).div_ceil(2);
        let ok = CodeUnitRange::new(0, mid)
            .ok()
            .and_then(|r| session.substring(r).ok())
            .is_some();
        if ok {
            lo = mid;
        } else {
            bound = mid.saturating_sub(1);
        }
    }
    let range = CodeUnitRange::new(0, lo).ok()?;
    session.substring(range).ok()
}

fn char_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(byte_idx, _)| byte_idx)
}

fn char_to_utf16(text: &str, char_idx: usize) -> u32 {
    let u16_count: usize = text.chars().take(char_idx).map(char::len_utf16).sum();
    u32::try_from(u16_count).unwrap_or(u32::MAX)
}

fn utf16_to_char(text: &str, target_u16: u32) -> usize {
    let target = usize::try_from(target_u16).unwrap_or(usize::MAX);
    let mut acc = 0_usize;
    let mut chars = 0_usize;
    for ch in text.chars() {
        if acc >= target {
            break;
        }
        acc = acc.saturating_add(ch.len_utf16());
        chars = chars.saturating_add(1);
    }
    chars
}

#[cfg(test)]
mod tests {
    use super::{CaretMove, ControlEditSession};

    #[test]
    fn caret_selection_cut_and_ime_composition_round_trip() {
        let mut edit = ControlEditSession::default();
        edit.sync_with_dom("hello world");
        assert_eq!(edit.text(), "hello world");

        edit.select_all();
        assert_eq!(edit.selected_text().as_deref(), Some("hello world"));
        assert_eq!(edit.insert_text("aux"), "aux");

        edit.move_caret(CaretMove::Home, false);
        edit.move_caret(CaretMove::Right, true);
        assert_eq!(edit.selected_text().as_deref(), Some("a"));
        assert_eq!(edit.cut_selection_or_all(), "a");
        assert_eq!(edit.text(), "ux");

        edit.move_caret(CaretMove::End, false);
        assert_eq!(edit.set_marked_text("にほん", (0, 3)), "uxにほん");
        assert!(edit.has_marked_text());
        assert_eq!(edit.commit_marked_text(Some("日本")), "ux日本");
        assert!(!edit.has_marked_text());

        assert_eq!(edit.set_marked_text("´", (0, 1)), "ux日本´");
        assert!(edit.cancel_marked_text());
        assert_eq!(edit.text(), "ux日本");
        assert!(!edit.has_marked_text());
    }
}
