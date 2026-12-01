//! Dedicated worker mailbox. Each direction keeps its own queue.

use std::collections::VecDeque;

use crate::error::WorkerError;

/// Two ordered queues between a page and one dedicated worker.
#[derive(Debug)]
pub struct DedicatedChannel {
    to_worker: VecDeque<Vec<u8>>,
    to_page: VecDeque<Vec<u8>>,
    closed: bool,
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
        }
    }

    /// Whether [`Self::close`] has been called.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Stops new posts. Messages already queued can still be received.
    pub const fn close(&mut self) {
        self.closed = true;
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
}
