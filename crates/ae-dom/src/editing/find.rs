//! Find-in-page over the document's rendered text.
//!
//! Spec: WHATWG HTML find-in-page. `script`, `style`, `noscript`, `inert`, and
//! `hidden` other than `until-found` are skipped. Closed `details` and
//! `hidden=until-found` stay searchable. Choosing the active match queues the
//! ancestor revealing algorithm; [`Document::flush_find_tasks`] runs it.
//! CSS `display`, scroll-into-view, and `window.find` are absent. Case-insensitive
//! search uses Unicode lowercase and only matches on original character boundaries.

use ae_base::NodeSlot;

use crate::document::{Document, NodeKind};
use crate::error::DomError;
use crate::types::{DispatchOutcome, EventInit};

use super::{BoundaryPoint, Range, byte_index, unit_len};

struct Piece {
    node: NodeSlot,
    text: String,
}

struct Fold {
    lower: String,
    bounds: Vec<(u32, u32)>,
}

impl Document {
    /// Replaces the find matches. An empty query clears them.
    ///
    /// Matches do not cross a block boundary. `whole_word` requires a
    /// non-alphanumeric character, or the segment edge, on both sides.
    ///
    /// # Errors
    /// Returns [`DomError::InvalidNode`] when the tree cannot be walked.
    pub fn find_text(
        &mut self,
        query: &str,
        case_sensitive: bool,
        whole_word: bool,
    ) -> Result<(), DomError> {
        self.find_matches.clear();
        self.find_active = None;
        if query.is_empty() {
            return Ok(());
        }
        let mut segments = Vec::new();
        let mut current = Vec::new();
        self.collect_find(self.root(), &mut segments, &mut current)?;
        flush_segment(&mut segments, &mut current);
        for segment in &segments {
            self.record_segment(segment, query, case_sensitive, whole_word)?;
        }
        Ok(())
    }

    /// Matches from the latest [`Self::find_text`] call, in tree order.
    #[must_use]
    pub fn find_matches(&self) -> &[Range] {
        &self.find_matches
    }

    /// Index of the active match, if one has been chosen.
    #[must_use]
    pub const fn active_find_match(&self) -> Option<u32> {
        self.find_active
    }

    /// Selects match `index` and queues ancestor revealing for its first node.
    ///
    /// # Errors
    /// Returns [`DomError::NotFound`] when `index` is outside the match list.
    pub fn activate_find_match(&mut self, index: u32) -> Result<(), DomError> {
        let position = usize::try_from(index).map_err(|_| DomError::NotFound)?;
        let range = *self.find_matches.get(position).ok_or(DomError::NotFound)?;
        self.set_selection(
            range.start().node,
            range.start().offset,
            range.end().node,
            range.end().offset,
        )?;
        self.find_active = Some(index);
        self.find_tasks.push(range.start().node);
        Ok(())
    }

    /// Runs queued ancestor-revealing tasks.
    ///
    /// `beforematch` is dispatched before `hidden=until-found` is removed.
    /// Opening a `details` element uses the existing `open` attribute path.
    ///
    /// # Errors
    /// Returns the DOM error from dispatch or from changing `hidden` or `open`.
    pub fn flush_find_tasks(&mut self) -> Result<Vec<DispatchOutcome>, DomError> {
        let tasks = std::mem::take(&mut self.find_tasks);
        let mut outcomes = Vec::new();
        for node in tasks {
            self.reveal_ancestors(node, &mut outcomes)?;
        }
        Ok(outcomes)
    }

    fn collect_find(
        &self,
        node: NodeSlot,
        segments: &mut Vec<Vec<Piece>>,
        current: &mut Vec<Piece>,
    ) -> Result<(), DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] == NodeKind::Text {
            let text = self.text(node)?.to_owned();
            if !text.is_empty() {
                current.push(Piece { node, text });
            }
            return Ok(());
        }
        if self.columns.kind[index] == NodeKind::Element {
            if self.find_skips(node)? {
                return Ok(());
            }
            let block = self.is_find_block(node)?;
            if block {
                flush_segment(segments, current);
            }
            for child in self.children(node) {
                self.collect_find(child, segments, current)?;
            }
            if block {
                flush_segment(segments, current);
            }
            return Ok(());
        }
        for child in self.children(node) {
            self.collect_find(child, segments, current)?;
        }
        Ok(())
    }

    fn find_skips(&self, element: NodeSlot) -> Result<bool, DomError> {
        let name = self.html_local_name(element)?;
        if matches!(name, Some("script" | "style" | "noscript")) {
            return Ok(true);
        }
        if self.attribute(element, "inert")?.is_some() {
            return Ok(true);
        }
        match self.attribute(element, "hidden")? {
            Some(value) if !value.eq_ignore_ascii_case("until-found") => Ok(true),
            _ => Ok(false),
        }
    }

    fn is_find_block(&self, element: NodeSlot) -> Result<bool, DomError> {
        Ok(self.html_local_name(element)?.is_some_and(block_name))
    }

    fn record_segment(
        &mut self,
        pieces: &[Piece],
        query: &str,
        case_sensitive: bool,
        whole_word: bool,
    ) -> Result<(), DomError> {
        let combined = combined_text(pieces);
        if case_sensitive {
            self.record_sensitive(pieces, &combined, query, whole_word)
        } else {
            self.record_insensitive(pieces, &combined, query, whole_word)
        }
    }

    fn record_sensitive(
        &mut self,
        pieces: &[Piece],
        combined: &str,
        query: &str,
        whole_word: bool,
    ) -> Result<(), DomError> {
        for (byte, _) in combined.match_indices(query) {
            let end_byte = byte + query.len();
            if whole_word && !word_bounded(combined, byte, end_byte) {
                continue;
            }
            let start = unit_len(&combined[..byte])?;
            let end = start
                .checked_add(unit_len(query)?)
                .ok_or(DomError::Capacity)?;
            self.push_match(pieces, start, end)?;
        }
        Ok(())
    }

    fn record_insensitive(
        &mut self,
        pieces: &[Piece],
        combined: &str,
        query: &str,
        whole_word: bool,
    ) -> Result<(), DomError> {
        let haystack = fold_text(combined)?;
        let needle = fold_text(query)?.lower;
        if needle.is_empty() {
            return Ok(());
        }
        for (byte, _) in haystack.lower.match_indices(&needle) {
            let end_byte = byte + needle.len();
            let Some(start_unit) = original_unit(&haystack, &haystack.lower[..byte])? else {
                continue;
            };
            let Some(end_unit) = original_unit(&haystack, &haystack.lower[..end_byte])? else {
                continue;
            };
            let start_byte = byte_index(combined, start_unit)?;
            let end = byte_index(combined, end_unit)?;
            if whole_word && !word_bounded(combined, start_byte, end) {
                continue;
            }
            self.push_match(pieces, start_unit, end_unit)?;
        }
        Ok(())
    }

    fn push_match(&mut self, pieces: &[Piece], start: u32, end: u32) -> Result<(), DomError> {
        let start_point = point_at(pieces, start)?;
        let end_point = point_at(pieces, end)?;
        let range = Range::set(
            self,
            start_point.node,
            start_point.offset,
            end_point.node,
            end_point.offset,
        )?;
        self.find_matches.push(range);
        Ok(())
    }

    fn reveal_ancestors(
        &mut self,
        node: NodeSlot,
        outcomes: &mut Vec<DispatchOutcome>,
    ) -> Result<(), DomError> {
        let plan = self.reveal_plan(node)?;
        for step in plan {
            match step {
                Reveal::UntilFound(element) => {
                    if !self.is_connected(element)? {
                        return Ok(());
                    }
                    self.reveal_until_found(element, outcomes)?;
                }
                Reveal::Details(element) => {
                    if !self.is_connected(element)? {
                        return Ok(());
                    }
                    self.reveal_details(element)?;
                }
            }
        }
        Ok(())
    }

    fn reveal_plan(&self, node: NodeSlot) -> Result<Vec<Reveal>, DomError> {
        let mut plan = Vec::new();
        let mut ancestor = Some(node);
        let limit = self.columns.kind.len().saturating_add(1);
        for _ in 0..limit {
            let Some(current) = ancestor else {
                return Ok(plan);
            };
            self.note_until_found(current, &mut plan)?;
            let index = self.must(current)?;
            let Some(parent) = self.columns.parent[index] else {
                return Ok(plan);
            };
            if self.html_local_name(parent)? == Some("details")
                && self.attribute(parent, "open")?.is_none()
                && !self.is_summary_slot(parent, current)?
            {
                plan.push(Reveal::Details(parent));
            }
            ancestor = Some(parent);
        }
        Err(DomError::InvalidNode)
    }

    fn note_until_found(&self, node: NodeSlot, plan: &mut Vec<Reveal>) -> Result<(), DomError> {
        let index = self.must(node)?;
        if self.columns.kind[index] != NodeKind::Element {
            return Ok(());
        }
        if self
            .attribute(node, "hidden")?
            .is_some_and(|value| value.eq_ignore_ascii_case("until-found"))
        {
            plan.push(Reveal::UntilFound(node));
        }
        Ok(())
    }

    fn is_summary_slot(&self, details: NodeSlot, node: NodeSlot) -> Result<bool, DomError> {
        if self.html_local_name(node)? != Some("summary") {
            return Ok(false);
        }
        for child in self.children(details) {
            if self.html_local_name(child)? == Some("summary") {
                return Ok(child == node);
            }
        }
        Ok(false)
    }

    fn reveal_until_found(
        &mut self,
        element: NodeSlot,
        outcomes: &mut Vec<DispatchOutcome>,
    ) -> Result<(), DomError> {
        if !self.still_until_found(element)? {
            return Ok(());
        }
        outcomes.push(self.dispatch(
            element,
            "beforematch",
            EventInit {
                bubbles: true,
                cancelable: false,
                composed: false,
            },
        )?);
        if self.is_connected(element)? && self.still_until_found(element)? {
            self.remove_attribute(element, "hidden")?;
        }
        Ok(())
    }

    fn still_until_found(&self, element: NodeSlot) -> Result<bool, DomError> {
        Ok(self
            .attribute(element, "hidden")?
            .is_some_and(|value| value.eq_ignore_ascii_case("until-found")))
    }

    fn reveal_details(&mut self, element: NodeSlot) -> Result<(), DomError> {
        if self.attribute(element, "open")?.is_none() {
            self.set_attribute(element, "open", "")?;
        }
        Ok(())
    }
}

enum Reveal {
    UntilFound(NodeSlot),
    Details(NodeSlot),
}

fn block_name(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "br"
            | "caption"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "html"
            | "li"
            | "main"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "tr"
            | "ul"
    )
}

fn flush_segment(segments: &mut Vec<Vec<Piece>>, current: &mut Vec<Piece>) {
    if !current.is_empty() {
        segments.push(std::mem::take(current));
    }
}

fn combined_text(pieces: &[Piece]) -> String {
    let mut combined = String::new();
    for piece in pieces {
        combined.push_str(&piece.text);
    }
    combined
}

fn point_at(pieces: &[Piece], unit: u32) -> Result<BoundaryPoint, DomError> {
    let mut seen = 0_u32;
    for (index, piece) in pieces.iter().enumerate() {
        let width = unit_len(&piece.text)?;
        let next = seen.checked_add(width).ok_or(DomError::Capacity)?;
        let last = index + 1 == pieces.len();
        if unit < next || last {
            return Ok(BoundaryPoint {
                node: piece.node,
                offset: unit.checked_sub(seen).ok_or(DomError::IndexSize)?,
            });
        }
        seen = next;
    }
    Err(DomError::IndexSize)
}

fn word_bounded(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start]
        .chars()
        .next_back()
        .is_none_or(|character| !character.is_alphanumeric());
    let after = text[end..]
        .chars()
        .next()
        .is_none_or(|character| !character.is_alphanumeric());
    before && after
}

fn fold_text(text: &str) -> Result<Fold, DomError> {
    let mut lower = String::new();
    let mut bounds = Vec::new();
    let mut original = 0_u32;
    let mut expanded = 0_u32;
    for character in text.chars() {
        bounds.push((expanded, original));
        let mut folded = String::new();
        for lower_character in character.to_lowercase() {
            folded.push(lower_character);
        }
        expanded = expanded
            .checked_add(unit_len(&folded)?)
            .ok_or(DomError::Capacity)?;
        lower.push_str(&folded);
        let width = u32::try_from(character.len_utf16()).map_err(|_| DomError::Capacity)?;
        original = original.checked_add(width).ok_or(DomError::Capacity)?;
    }
    bounds.push((expanded, original));
    Ok(Fold { lower, bounds })
}

fn original_unit(fold: &Fold, prefix: &str) -> Result<Option<u32>, DomError> {
    let unit = unit_len(prefix)?;
    Ok(fold
        .bounds
        .iter()
        .find(|(expanded, _)| *expanded == unit)
        .map(|(_, original)| *original))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{EventPhase, ListenerEffect, ListenerOptions};

    fn record_listener() -> ListenerOptions {
        ListenerOptions {
            capture: false,
            once: false,
            passive: false,
            effect: ListenerEffect::Record,
        }
    }

    #[test]
    fn find_skips_hidden_text_and_reveals_the_active_match() -> Result<(), DomError> {
        let mut document = Document::new()?;
        let script = document.create_element("script")?;
        let hidden = document.create_element("div")?;
        let until = document.create_element("div")?;
        let first = document.create_element("p")?;
        let second = document.create_element("p")?;
        let details = document.create_element("details")?;
        let summary = document.create_element("summary")?;
        let secret = document.create_element("p")?;
        let skipped = document.create_text("skip")?;
        let gone = document.create_text("gone")?;
        let gem = document.create_text("gem")?;
        let hello_a = document.create_text("hel")?;
        let hello_b = document.create_text("lo")?;
        let world = document.create_text("world")?;
        let title = document.create_text("Title")?;
        let secret_text = document.create_text("Secret")?;
        document.append_child(script, skipped)?;
        document.set_attribute(hidden, "hidden", "")?;
        document.append_child(hidden, gone)?;
        document.set_attribute(until, "hidden", "until-found")?;
        document.append_child(until, gem)?;
        let span = document.create_element("span")?;
        document.append_child(span, hello_b)?;
        document.append_child(first, hello_a)?;
        document.append_child(first, span)?;
        document.append_child(second, world)?;
        document.append_child(summary, title)?;
        document.append_child(secret, secret_text)?;
        document.append_child(details, summary)?;
        document.append_child(details, secret)?;
        let page = document.create_element("div")?;
        for node in [script, hidden, until, first, second, details] {
            document.append_child(page, node)?;
        }
        document.append_child(document.root(), page)?;
        document.add_listener(until, "beforematch", record_listener())?;

        document.find_text("hello", false, false)?;
        assert_eq!(document.find_matches().len(), 1);
        assert_eq!(document.find_matches()[0].extract(&document)?, "hello");
        document.find_text("lo w", true, false)?;
        assert_eq!(document.find_matches(), []);
        document.find_text("skip", true, false)?;
        assert_eq!(document.find_matches(), []);
        document.find_text("gone", true, false)?;
        assert_eq!(document.find_matches(), []);
        document.find_text("hel", true, true)?;
        assert_eq!(document.find_matches(), []);
        document.find_text("gem", true, false)?;
        assert_eq!(document.find_matches().len(), 1);
        document.activate_find_match(0)?;
        assert_eq!(document.extract_selection()?, "gem");
        assert_eq!(document.attribute(until, "hidden")?, Some("until-found"));
        let outcomes = document.flush_find_tasks()?;
        assert_eq!(outcomes[0].trace[0].target, until);
        assert_eq!(outcomes[0].trace[0].phase, EventPhase::AtTarget);
        assert_eq!(document.attribute(until, "hidden")?, None);

        document.find_text("Secret", true, true)?;
        assert!(!document.details_open(details)?);
        document.activate_find_match(0)?;
        document.flush_find_tasks()?;
        assert!(document.details_open(details)?);
        Ok(())
    }
}
