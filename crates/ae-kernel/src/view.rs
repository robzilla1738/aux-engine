#![forbid(unsafe_code)]

//! Per-frame view generations and stale-frame rejection.
//!
//! Every navigation opens a fresh view generation. A frame must match the
//! frame's current `(view, nav)` and be newer than the last accepted sequence;
//! anything else is rejected as stale instead of being presented. That is what
//! makes a late frame from a killed or reloaded renderer harmless.

use std::collections::HashMap;

use ae_base::{FrameId, ProcessId};
use ae_ipc_schema::{FrameSeq, NavId, ViewId};

/// Why a frame was not presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleReason {
    /// The frame's view generation is not the current one.
    SupersededView,
    /// Same view, but the frame answers an older navigation.
    OlderNavigation,
    /// Same view and navigation, but the sequence does not advance.
    ReplayedSequence,
    /// The frame's process no longer owns the frame.
    ForeignProcess,
}

impl StaleReason {
    /// Stable trace text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SupersededView => "superseded-view",
            Self::OlderNavigation => "older-navigation",
            Self::ReplayedSequence => "replayed-sequence",
            Self::ForeignProcess => "foreign-process",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Book {
    view: ViewId,
    nav: NavId,
    process: ProcessId,
    last_frame: FrameSeq,
    presented: u64,
}

/// View generations for one session.
#[derive(Debug, Default)]
pub struct ViewBook {
    entries: HashMap<FrameId, Book>,
    /// Frame sequence to give the next document of a frame, kept across the
    /// drop so a reused view id never replays a sequence the kernel already saw.
    next_seq: HashMap<FrameId, u64>,
    next_view: u64,
}

impl ViewBook {
    /// Opens a new generation and navigation for `frame`.
    ///
    /// # Errors
    /// Returns `None` when the view id space is exhausted.
    pub fn open(&mut self, frame: FrameId, process: ProcessId) -> Option<(ViewId, NavId, u64)> {
        self.next_view = self.next_view.checked_add(1)?;
        // A frame keeps its view id for the whole session: the renderer can then
        // keep the ring and any per-view resource across documents, and only the
        // navigation advances.
        let view = match self.entries.get(&frame) {
            Some(book) => book.view,
            None => ViewId::new(self.next_view)?,
        };
        let nav = NavId::new(self.next_view);
        let first = self.next_seq.get(&frame).copied().unwrap_or(1);
        self.entries.insert(
            frame,
            Book {
                view,
                nav,
                process,
                last_frame: FrameSeq::ZERO,
                presented: 0,
            },
        );
        Some((view, nav, first))
    }

    /// Opens a generation using a pre-allocated globally unique `view_id`
    /// (for tabs sharing a single [`crate::BrowserKernel`] renderer process).
    pub fn open_with_view(
        &mut self,
        frame: FrameId,
        process: ProcessId,
        view_id: ViewId,
        nav: NavId,
    ) -> (ViewId, NavId, u64) {
        let view = match self.entries.get(&frame) {
            Some(book) => book.view,
            None => view_id,
        };
        let first = self.next_seq.get(&frame).copied().unwrap_or(1);
        self.entries.insert(
            frame,
            Book {
                view,
                nav,
                process,
                last_frame: FrameSeq::ZERO,
                presented: 0,
            },
        );
        (view, nav, first)
    }

    /// Rebinds `frame` to a replacement process without changing its generation,
    /// which makes every in-flight frame from the dead process stale.
    pub fn rebind(&mut self, frame: FrameId, process: ProcessId) {
        if let Some(book) = self.entries.get_mut(&frame) {
            book.process = process;
            book.last_frame = FrameSeq::ZERO;
        }
    }

    /// Current generation of `frame`.
    #[must_use]
    pub fn current(&self, frame: FrameId) -> Option<(ViewId, NavId, ProcessId)> {
        self.entries
            .get(&frame)
            .map(|book| (book.view, book.nav, book.process))
    }

    /// Frames presented so far on `frame`.
    #[must_use]
    pub fn presented(&self, frame: FrameId) -> u64 {
        self.entries.get(&frame).map_or(0, |book| book.presented)
    }

    /// Decides whether a frame may be presented.
    ///
    /// # Errors
    /// Returns the reason the frame is stale.
    pub fn accept(
        &mut self,
        frame: FrameId,
        view: ViewId,
        nav: NavId,
        seq: FrameSeq,
    ) -> Result<(), StaleReason> {
        let Some(book) = self.entries.get_mut(&frame) else {
            return Err(StaleReason::SupersededView);
        };
        if book.view != view {
            return Err(StaleReason::SupersededView);
        }
        if book.nav != nav {
            return Err(StaleReason::OlderNavigation);
        }
        if seq <= book.last_frame {
            return Err(StaleReason::ReplayedSequence);
        }
        book.last_frame = seq;
        book.presented = book.presented.saturating_add(1);
        self.next_seq.insert(frame, seq.raw().saturating_add(1));
        Ok(())
    }

    /// Makes every future frame from `process` for `frame` stale (used when a
    /// child is killed but the frame is not yet rebound).
    pub fn orphan(&mut self, frame: FrameId, process: ProcessId) {
        if let Some(book) = self.entries.get_mut(&frame)
            && book.process == process
        {
            book.process = ProcessId::new(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_superseded_older_and_replayed_frames() -> Result<(), StaleReason> {
        let mut book = ViewBook::default();
        let frame = FrameId::new(1);
        let (view, nav, first) = book
            .open(frame, ProcessId::new(9))
            .ok_or(StaleReason::SupersededView)?;
        assert_eq!(first, 1);
        let one = FrameSeq::new(1).ok_or(StaleReason::ReplayedSequence)?;
        let two = FrameSeq::new(2).ok_or(StaleReason::ReplayedSequence)?;

        book.accept(frame, view, nav, one)?;
        // Same frame again is stale.
        assert_eq!(
            book.accept(frame, view, nav, one),
            Err(StaleReason::ReplayedSequence)
        );
        book.accept(frame, view, nav, two)?;

        // A fresh generation retires the old one.
        let (new_view, new_nav, after) = book
            .open(frame, ProcessId::new(10))
            .ok_or(StaleReason::SupersededView)?;
        // The next document continues the sequence instead of replaying it.
        assert_eq!(after, 3);
        // And the view id is reused, so per-view resources survive.
        assert_eq!(new_view, view);
        // Same view id, retired navigation: the frame is stale by navigation.
        assert_eq!(
            book.accept(
                frame,
                view,
                nav,
                FrameSeq::new(9).ok_or(StaleReason::ReplayedSequence)?
            ),
            Err(StaleReason::OlderNavigation)
        );
        assert_eq!(
            book.accept(
                frame,
                new_view,
                nav,
                FrameSeq::new(9).ok_or(StaleReason::ReplayedSequence)?
            ),
            Err(StaleReason::OlderNavigation)
        );
        book.accept(
            frame,
            new_view,
            new_nav,
            FrameSeq::new(1).ok_or(StaleReason::ReplayedSequence)?,
        )?;
        Ok(())
    }
}
