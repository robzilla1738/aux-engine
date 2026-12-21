//! Dedicated worker mailbox. Each direction keeps its own queue.
//!
//! Spec: WHATWG HTML §10.2.4 (`Worker.postMessage`) and §10.2.6 (`terminate`).
//! `close` stops new posts but keeps already queued messages deliverable;
//! `terminate` also discards queued messages, as terminating a dedicated
//! worker stops its event loop immediately.

use std::collections::VecDeque;

use ae_storage::{Graph, NodeId};

use crate::error::WorkerError;
use crate::message::{decode_clone, encode_clone};

/// Two ordered queues between a page and one dedicated worker.
#[derive(Debug)]
pub struct DedicatedChannel {
    to_worker: VecDeque<Vec<u8>>,
    to_page: VecDeque<Vec<u8>>,
    closed: bool,
    terminated: bool,
}

impl Default for DedicatedChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl DedicatedChannel {
    /// Empty open channel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            to_worker: VecDeque::new(),
            to_page: VecDeque::new(),
            closed: false,
            terminated: false,
        }
    }

    /// Whether [`Self::close`] has been called.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether [`Self::terminate`] has been called.
    #[must_use]
    pub const fn is_terminated(&self) -> bool {
        self.terminated
    }

    /// Stops new posts. Messages already queued can still be received.
    pub const fn close(&mut self) {
        self.closed = true;
    }

    /// Terminates the worker: stops new posts and discards both queues.
    ///
    /// Spec: WHATWG HTML §10.2.6 (`Worker.terminate`).
    pub fn terminate(&mut self) {
        self.closed = true;
        self.terminated = true;
        self.to_worker.clear();
        self.to_page.clear();
    }

    /// Queues `body` for the worker.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] after [`Self::close`].
    pub fn post_to_worker(&mut self, body: Vec<u8>) -> Result<(), WorkerError> {
        enqueue(self.closed, &mut self.to_worker, body)
    }

    /// Queues `body` for the page.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] after [`Self::close`].
    pub fn post_to_page(&mut self, body: Vec<u8>) -> Result<(), WorkerError> {
        enqueue(self.closed, &mut self.to_page, body)
    }

    /// Next message for the worker, in post order.
    #[must_use]
    pub fn recv_worker(&mut self) -> Option<Vec<u8>> {
        self.to_worker.pop_front()
    }

    /// Next message for the page, in post order.
    #[must_use]
    pub fn recv_page(&mut self) -> Option<Vec<u8>> {
        self.to_page.pop_front()
    }

    /// Structured-clones `root` into the worker queue, transferring
    /// `transfer` buffers and detaching them on `source`.
    ///
    /// Spec: WHATWG HTML §9.5 and §10.2.4 (`Worker.postMessage`).
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] or [`WorkerError::DataClone`].
    pub fn post_clone_to_worker(
        &mut self,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.closed {
            return Err(WorkerError::Closed);
        }
        let bytes = encode_clone(source, root, transfer)?;
        self.to_worker.push_back(bytes);
        Ok(())
    }

    /// Structured-clones `root` into the page queue.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] or [`WorkerError::DataClone`].
    pub fn post_clone_to_page(
        &mut self,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.closed {
            return Err(WorkerError::Closed);
        }
        let bytes = encode_clone(source, root, transfer)?;
        self.to_page.push_back(bytes);
        Ok(())
    }

    /// Deserializes the next cloned message for the worker.
    ///
    /// # Errors
    /// Returns [`WorkerError::DataClone`] when the queued bytes are not a
    /// structured-clone record.
    pub fn recv_clone_worker(&mut self) -> Result<Option<(Graph, NodeId)>, WorkerError> {
        match self.to_worker.pop_front() {
            Some(bytes) => decode_clone(&bytes).map(Some),
            None => Ok(None),
        }
    }

    /// Deserializes the next cloned message for the page.
    ///
    /// # Errors
    /// Returns [`WorkerError::DataClone`] when the queued bytes are not a
    /// structured-clone record.
    pub fn recv_clone_page(&mut self) -> Result<Option<(Graph, NodeId)>, WorkerError> {
        match self.to_page.pop_front() {
            Some(bytes) => decode_clone(&bytes).map(Some),
            None => Ok(None),
        }
    }
}

fn enqueue(closed: bool, queue: &mut VecDeque<Vec<u8>>, body: Vec<u8>) -> Result<(), WorkerError> {
    if closed {
        return Err(WorkerError::Closed);
    }
    queue.push_back(body);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedicated_queues_stay_ordered_and_separate() -> Result<(), WorkerError> {
        let mut channel = DedicatedChannel::new();
        channel.post_to_worker(b"one".to_vec())?;
        channel.post_to_page(b"page".to_vec())?;
        channel.post_to_worker(b"two".to_vec())?;
        assert_eq!(channel.recv_worker(), Some(b"one".to_vec()));
        assert_eq!(channel.recv_worker(), Some(b"two".to_vec()));
        assert_eq!(channel.recv_worker(), None);
        channel.close();
        assert!(channel.is_closed());
        assert_eq!(channel.recv_page(), Some(b"page".to_vec()));
        assert!(matches!(
            channel.post_to_worker(b"late".to_vec()),
            Err(WorkerError::Closed)
        ));
        assert_eq!(channel.recv_page(), None);
        Ok(())
    }

    #[test]
    fn dedicated_clone_transfer_detaches_source_and_terminate_discards_queues()
    -> Result<(), WorkerError> {
        use ae_storage::{Graph, ValueNode};

        let mut source = Graph::new();
        let buffer = source.push(ValueNode::ArrayBuffer {
            bytes: b"payload".to_vec(),
            detached: false,
        });
        let mut channel = DedicatedChannel::new();
        channel.post_clone_to_worker(&mut source, buffer, &[buffer])?;
        assert_eq!(
            source.get(buffer),
            Some(&ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true,
            })
        );
        let (received, root) = channel.recv_clone_worker()?.ok_or(WorkerError::Closed)?;
        let Some(ValueNode::ArrayBuffer { bytes, detached }) = received.get(root) else {
            return Err(WorkerError::DataClone);
        };
        assert_eq!(bytes.as_slice(), b"payload");
        assert!(!*detached);

        // Transferring a duplicated buffer or a non-buffer rejects and queues nothing.
        let duplicate = source.push(ValueNode::ArrayBuffer {
            bytes: vec![1],
            detached: false,
        });
        let root = source.push(ValueNode::Boolean(true));
        assert!(matches!(
            channel.post_clone_to_worker(&mut source, root, &[duplicate, duplicate]),
            Err(WorkerError::DataClone)
        ));
        assert_eq!(channel.recv_clone_worker()?, None);

        channel.post_to_worker(b"queued".to_vec())?;
        channel.post_to_page(b"queued-page".to_vec())?;
        channel.terminate();
        assert!(channel.is_terminated());
        assert!(channel.is_closed());
        assert_eq!(channel.recv_worker(), None);
        assert_eq!(channel.recv_page(), None);
        assert!(matches!(
            channel.post_to_worker(b"late".to_vec()),
            Err(WorkerError::Closed)
        ));
        Ok(())
    }
}
