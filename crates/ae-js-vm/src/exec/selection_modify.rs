//! Caret movement for `Selection.modify`: the document's text as one run, with
//! UAX #29 boundaries.
//!
//! Spec: Selection API, `Selection.modify()`; UAX #29 §3 and §4.

use icu_segmenter::options::WordBreakOptions;
use icu_segmenter::{GraphemeClusterSegmenter, WordSegmenter};

use super::{Fail, Interp};
use crate::SelectionPoint;

const NODE_TYPE_ELEMENT: u16 = 1;
const NODE_TYPE_TEXT: u16 = 3;

/// Which boundary a step stops at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The next grapheme cluster edge.
    Character,
    /// The far edge of the next word, passing punctuation and space.
    Word,
}

/// One text node's place in the run, in bytes.
#[derive(Debug, Clone, Copy)]
struct Piece {
    node: u64,
    start: usize,
    end: usize,
}

/// The text of one tree. A newline separates blocks, so no word crosses one.
#[derive(Debug, Default)]
struct TextRun {
    text: String,
    pieces: Vec<Piece>,
    /// Where the starting boundary point falls.
    origin: Option<usize>,
}

impl TextRun {
    fn end_block(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push('\n');
        }
    }

    /// The boundary point at byte `at`: the node the caret arrived through.
    fn point(&self, at: usize, forward: bool) -> Option<SelectionPoint> {
        let inside = |piece: &&Piece| {
            if forward {
                piece.start < at && at <= piece.end
            } else {
                piece.start <= at && at < piece.end
            }
        };
        let piece = self
            .pieces
            .iter()
            .find(inside)
            .or_else(|| self.pieces.iter().rev().find(|piece| piece.end <= at))
            .or_else(|| self.pieces.first())?;
        let within = at.clamp(piece.start, piece.end);
        let units = self.text.get(piece.start..within)?.encode_utf16().count();
        Some(SelectionPoint {
            node: piece.node,
            offset: u32::try_from(units).ok()?,
        })
    }
}

enum Visit {
    Enter(u64),
    /// The boundary point of an element sits here.
    Origin,
    LeaveBlock,
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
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

/// The byte offset of UTF-16 offset `units` in `text`.
fn byte_offset(text: &str, units: u32) -> usize {
    let mut seen = 0_u32;
    for (index, ch) in text.char_indices() {
        if seen >= units {
            return index;
        }
        seen = seen.saturating_add(u32::try_from(ch.len_utf16()).unwrap_or(2));
    }
    text.len()
}

fn next_boundary(text: &str, from: usize, step: Step) -> Result<usize, ()> {
    if step == Step::Character {
        let edges = GraphemeClusterSegmenter::new().segment_str(text);
        return Ok(edges
            .into_iter()
            .find(|&edge| edge > from)
            .unwrap_or(text.len()));
    }
    let segmenter = WordSegmenter::try_new_auto(WordBreakOptions::default()).map_err(|_| ())?;
    let found = segmenter
        .as_borrowed()
        .segment_str(text)
        .iter_with_word_type()
        .find(|(end, kind)| *end > from && kind.is_word_like())
        .map(|(end, _)| end);
    Ok(found.unwrap_or(text.len()))
}

fn previous_boundary(text: &str, from: usize, step: Step) -> Result<usize, ()> {
    if step == Step::Character {
        let edges = GraphemeClusterSegmenter::new().segment_str(text);
        return Ok(edges
            .into_iter()
            .take_while(|&edge| edge < from)
            .last()
            .unwrap_or(0));
    }
    let segmenter = WordSegmenter::try_new_auto(WordBreakOptions::default()).map_err(|_| ())?;
    let mut start = 0;
    let mut found = 0;
    for (end, kind) in segmenter
        .as_borrowed()
        .segment_str(text)
        .iter_with_word_type()
    {
        if start >= from {
            break;
        }
        if end > start && kind.is_word_like() {
            found = start;
        }
        start = end;
    }
    Ok(found)
}

impl<'gc> Interp<'gc> {
    /// Where one step from `from` lands; `from` itself at the edge of the tree.
    pub(super) fn selection_step(
        &mut self,
        from: SelectionPoint,
        forward: bool,
        step: Step,
    ) -> Result<SelectionPoint, Fail<'gc>> {
        let run = self.selection_text_run(from)?;
        let Some(origin) = run.origin else {
            return Ok(from);
        };
        let target = if forward {
            next_boundary(&run.text, origin, step)
        } else {
            previous_boundary(&run.text, origin, step)
        };
        let Ok(target) = target else {
            return Err(self.type_error("word segmentation data is unavailable"));
        };
        Ok(run.point(target, forward).unwrap_or(from))
    }

    /// Collects the text of the tree holding `from`, in tree order.
    fn selection_text_run(&mut self, from: SelectionPoint) -> Result<TextRun, Fail<'gc>> {
        let mut root = from.node;
        while let Some(parent) = self.dom_host_call(|host| host.parent(root))? {
            root = parent;
        }
        let mut run = TextRun::default();
        let mut pending = vec![Visit::Enter(root)];
        while let Some(visit) = pending.pop() {
            match visit {
                Visit::Origin => run.origin = Some(run.text.len()),
                Visit::LeaveBlock => run.end_block(),
                Visit::Enter(node) => self.selection_visit(node, from, &mut run, &mut pending)?,
            }
        }
        Ok(run)
    }

    fn selection_visit(
        &mut self,
        node: u64,
        from: SelectionPoint,
        run: &mut TextRun,
        pending: &mut Vec<Visit>,
    ) -> Result<(), Fail<'gc>> {
        let kind = self.dom_host_call(|host| host.node_type(node))?;
        if kind == NODE_TYPE_TEXT {
            let text = self.dom_host_call(|host| host.text_content(node))?;
            let start = run.text.len();
            if node == from.node {
                run.origin = Some(start + byte_offset(&text, from.offset));
            }
            run.text.push_str(&text);
            run.pieces.push(Piece {
                node,
                start,
                end: run.text.len(),
            });
            return Ok(());
        }
        if kind == NODE_TYPE_ELEMENT {
            let name = self.dom_host_call(|host| host.local_name(node))?;
            if matches!(name.as_str(), "head" | "script" | "style" | "template") {
                return Ok(());
            }
            if name == "br" {
                run.text.push('\n');
            }
            if is_block(&name) {
                run.end_block();
                pending.push(Visit::LeaveBlock);
            }
        }
        let children = self.dom_host_call(|host| host.child_nodes(node))?;
        let marked = (node == from.node).then(|| {
            usize::try_from(from.offset).map_or(children.len(), |o| o.min(children.len()))
        });
        if marked == Some(children.len()) {
            pending.push(Visit::Origin);
        }
        for (index, child) in children.into_iter().enumerate().rev() {
            pending.push(Visit::Enter(child));
            if marked == Some(index) {
                pending.push(Visit::Origin);
            }
        }
        Ok(())
    }
}
