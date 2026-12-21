//! One worklet message port with a real frame clock.
//!
//! Spec: WHATWG HTML §10.5 (worklets) and §9.5 (`postMessage` structured
//! clone with transfer). Frame `n` is due at
//! `origin + (n * 1_000_000_000) / hz`. [`WorkletPort::poll`] returns nothing
//! before that deadline and does not take a message. A late wake delivers one
//! queued message, jumps to the latest due frame, and records the skipped
//! indexes. Those counts are scheduler accounting, not a display measurement.
//! Closing or terminating the port drops queued messages, as terminating the
//! worklet global scope stops its event loop.

use std::collections::VecDeque;

use ae_storage::{Graph, NodeId};

use crate::error::WorkerError;
use crate::message::{decode_clone, encode_clone};

const MAX_HZ: u32 = 240;

/// A frame the worklet port is ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkletFrame {
    /// Frame index. Frame 0 is due at the origin.
    pub index: u64,
    /// Absolute nanosecond deadline of `index`.
    pub deadline_ns: u64,
    /// Indexes jumped since the previous delivered frame.
    pub skipped: u64,
    /// The oldest queued message, if any.
    pub message: Option<Vec<u8>>,
}

impl WorkletFrame {
    /// Decodes a frame message enqueued by [`WorkletPort::post_clone`].
    ///
    /// # Errors
    /// Returns [`WorkerError::DataClone`] when there is no message or the
    /// queued bytes are not a structured-clone record.
    pub fn decode_clone_message(&self) -> Result<(Graph, NodeId), WorkerError> {
        let bytes = self.message.as_deref().ok_or(WorkerError::DataClone)?;
        decode_clone(bytes)
    }
}

/// Single port plus the frame cursor.
#[derive(Debug)]
pub struct WorkletPort {
    origin_ns: u64,
    target_hz: u32,
    next_index: u64,
    skipped: u64,
    inbox: VecDeque<Vec<u8>>,
    closed: bool,
}

impl WorkletPort {
    /// Port whose frame 0 is due at `origin_ns`.
    ///
    /// # Errors
    /// Returns [`WorkerError::InvalidRate`] when `target_hz` is outside `1..=240`.
    pub fn new(origin_ns: u64, target_hz: u32) -> Result<Self, WorkerError> {
        if target_hz == 0 || target_hz > MAX_HZ {
            return Err(WorkerError::InvalidRate);
        }
        Ok(Self {
            origin_ns,
            target_hz,
            next_index: 0,
            skipped: 0,
            inbox: VecDeque::new(),
            closed: false,
        })
    }

    /// Configured rate.
    #[must_use]
    pub const fn target_hz(&self) -> u32 {
        self.target_hz
    }

    /// Sum of skipped indexes across late wakes.
    #[must_use]
    pub const fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Absolute deadline of `index`.
    ///
    /// # Errors
    /// Returns [`WorkerError::Overflow`] when the product does not fit in `u64`.
    pub fn deadline_ns(&self, index: u64) -> Result<u64, WorkerError> {
        self.deadline(index)
    }

    /// Whether [`Self::close`] or [`Self::terminate`] was called.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Closes the port, discarding queued messages. Later polls return `None`
    /// and later posts are dropped.
    pub fn close(&mut self) {
        self.closed = true;
        self.inbox.clear();
    }

    /// Terminates the worklet scope, which closes the port and drops queued
    /// messages.
    pub fn terminate(&mut self) {
        self.close();
    }

    /// Queues one message. The port delivers it on a later due [`Self::poll`].
    pub fn post(&mut self, body: Vec<u8>) {
        if !self.closed {
            self.inbox.push_back(body);
        }
    }

    /// Structured-clones `root` and queues it for the next due poll,
    /// transferring `transfer` buffers and detaching them on `source`.
    ///
    /// Spec: WHATWG HTML §10.5 (worklet `postMessage`) and §9.5.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] or [`WorkerError::DataClone`].
    pub fn post_clone(
        &mut self,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.closed {
            return Err(WorkerError::Closed);
        }
        let bytes = encode_clone(source, root, transfer)?;
        self.inbox.push_back(bytes);
        Ok(())
    }

    /// Delivers at most one message when `now_ns` has reached the next deadline.
    ///
    /// # Errors
    /// Returns [`WorkerError::Overflow`] or [`WorkerError::Schedule`] when the
    /// deadline formula cannot name a frame.
    pub fn poll(&mut self, now_ns: u64) -> Result<Option<WorkletFrame>, WorkerError> {
        if self.closed {
            return Ok(None);
        }
        let next_deadline = self.deadline(self.next_index)?;
        if now_ns < next_deadline {
            return Ok(None);
        }
        let due = self.due_index(now_ns)?;
        let index = due.max(self.next_index);
        let skipped = index
            .checked_sub(self.next_index)
            .ok_or(WorkerError::Overflow)?;
        let deadline_ns = self.deadline(index)?;
        self.skipped = self
            .skipped
            .checked_add(skipped)
            .ok_or(WorkerError::Overflow)?;
        self.next_index = index.checked_add(1).ok_or(WorkerError::Overflow)?;
        Ok(Some(WorkletFrame {
            index,
            deadline_ns,
            skipped,
            message: self.inbox.pop_front(),
        }))
    }

    fn deadline(&self, index: u64) -> Result<u64, WorkerError> {
        let hz = u64::from(self.target_hz);
        let product = index
            .checked_mul(1_000_000_000)
            .ok_or(WorkerError::Overflow)?;
        self.origin_ns
            .checked_add(product / hz)
            .ok_or(WorkerError::Overflow)
    }

    fn due_index(&self, now_ns: u64) -> Result<u64, WorkerError> {
        let mut index = self.estimate_due(now_ns)?;
        let deadline = self.deadline(index)?;
        if deadline < now_ns {
            index = index.checked_add(1).ok_or(WorkerError::Overflow)?;
        } else if index > 0 {
            let previous = self.deadline(index - 1)?;
            if previous >= now_ns {
                index -= 1;
            }
        }
        let deadline = self.deadline(index)?;
        if deadline < now_ns {
            return Err(WorkerError::Schedule);
        }
        if index > 0 {
            let previous = self.deadline(index - 1)?;
            if previous >= now_ns {
                return Err(WorkerError::Schedule);
            }
        }
        Ok(index)
    }

    fn estimate_due(&self, now_ns: u64) -> Result<u64, WorkerError> {
        if now_ns <= self.origin_ns {
            return Ok(0);
        }
        let elapsed = now_ns - self.origin_ns;
        let hz = u64::from(self.target_hz);
        let numerator = elapsed.checked_mul(hz).ok_or(WorkerError::Overflow)?;
        let mut index = numerator / 1_000_000_000;
        if numerator % 1_000_000_000 != 0 {
            index = index.checked_add(1).ok_or(WorkerError::Overflow)?;
        }
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_waits_for_the_deadline_and_counts_skipped_frames() -> Result<(), WorkerError> {
        assert!(matches!(
            WorkletPort::new(0, 0),
            Err(WorkerError::InvalidRate)
        ));
        assert!(matches!(
            WorkletPort::new(0, 241),
            Err(WorkerError::InvalidRate)
        ));

        let mut port = WorkletPort::new(0, 120)?;
        let start = port.deadline_ns(0)?;
        let end = port.deadline_ns(120)?;
        assert_eq!(end - start, 1_000_000_000);
        port.post(b"a".to_vec());
        port.post(b"b".to_vec());
        let first = port.poll(0)?.ok_or(WorkerError::Schedule)?;
        assert_eq!(first.index, 0);
        assert_eq!(first.skipped, 0);
        assert_eq!(first.message, Some(b"a".to_vec()));
        let early = port
            .deadline_ns(1)?
            .checked_sub(1)
            .ok_or(WorkerError::Overflow)?;
        assert!(port.poll(early)?.is_none());

        let late_at = port.deadline_ns(3)?;
        let late = port.poll(late_at)?.ok_or(WorkerError::Schedule)?;
        assert_eq!(late.index, 3);
        assert_eq!(late.deadline_ns, late_at);
        assert_eq!(late.skipped, 2);
        assert_eq!(late.message, Some(b"b".to_vec()));
        assert!(port.poll(late_at)?.is_none());
        assert_eq!(port.skipped(), 2);
        Ok(())
    }

    #[test]
    fn worklet_clone_transfer_and_terminate_drop_the_inbox() -> Result<(), WorkerError> {
        use ae_storage::{Graph, ValueNode};

        let mut port = WorkletPort::new(0, 60)?;
        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: b"frame".to_vec(),
            detached: false,
        });
        port.post_clone(&mut graph, buffer, &[buffer])?;
        assert_eq!(
            graph.get(buffer),
            Some(&ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true,
            })
        );
        let frame = port.poll(0)?.ok_or(WorkerError::Schedule)?;
        let (mut graph, root) = frame.decode_clone_message()?;
        assert_eq!(
            graph.get(root),
            Some(&ValueNode::ArrayBuffer {
                bytes: b"frame".to_vec(),
                detached: false,
            })
        );
        let mut empty = WorkletPort::new(0, 60)?;
        empty.post(b"raw".to_vec());
        let frame = empty.poll(0)?.ok_or(WorkerError::Schedule)?;
        assert!(matches!(
            frame.decode_clone_message(),
            Err(WorkerError::DataClone)
        ));

        port.post(b"queued".to_vec());
        port.terminate();
        assert!(port.is_closed());
        assert_eq!(port.poll(1_000_000_000)?, None);
        assert!(matches!(
            port.post_clone(&mut graph, buffer, &[]),
            Err(WorkerError::Closed)
        ));
        Ok(())
    }
}
