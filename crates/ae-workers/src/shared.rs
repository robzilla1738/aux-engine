//! Shared worker mailbox. Clients have private queues and one worker inbox.

use std::collections::{BTreeMap, VecDeque};

use crate::error::WorkerError;

/// One worker inbox plus a queue for each connected client.
#[derive(Debug)]
pub struct SharedWorker {
    next_id: u64,
    clients: BTreeMap<u64, VecDeque<Vec<u8>>>,
    inbox: VecDeque<(u64, Vec<u8>)>,
}

impl Default for SharedWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedWorker {
    /// Worker with no clients.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            clients: BTreeMap::new(),
            inbox: VecDeque::new(),
        }
    }

    /// Connects a client and returns its id.
    ///
    /// # Errors
    /// Returns [`WorkerError::Overflow`] when the id counter is exhausted.
    pub fn connect(&mut self) -> Result<u64, WorkerError> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(WorkerError::Overflow)?;
        self.clients.insert(id, VecDeque::new());
        Ok(id)
    }

    /// Queues `body` on the worker inbox, tagged with `client`.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` is not connected.
    pub fn post_from_client(&mut self, client: u64, body: Vec<u8>) -> Result<(), WorkerError> {
        if !self.clients.contains_key(&client) {
            return Err(WorkerError::UnknownClient);
        }
        self.inbox.push_back((client, body));
        Ok(())
    }

    /// Next inbox message, in post order.
    #[must_use]
    pub fn recv_worker(&mut self) -> Option<(u64, Vec<u8>)> {
        self.inbox.pop_front()
    }

    /// Queues an owned copy of `body` for one client.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` is not connected.
    pub fn post_to_client(&mut self, client: u64, body: Vec<u8>) -> Result<(), WorkerError> {
        let queue = self
            .clients
            .get_mut(&client)
            .ok_or(WorkerError::UnknownClient)?;
        queue.push_back(body);
        Ok(())
    }

    /// Queues a separate copy of `body` for every connected client.
    pub fn broadcast(&mut self, body: &[u8]) {
        for queue in self.clients.values_mut() {
            queue.push_back(body.to_vec());
        }
    }

    /// Next message for `client`.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` is not connected.
    /// An empty queue is `Ok(None)`.
    pub fn recv_client(&mut self, client: u64) -> Result<Option<Vec<u8>>, WorkerError> {
        let queue = self
            .clients
            .get_mut(&client)
            .ok_or(WorkerError::UnknownClient)?;
        Ok(queue.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_inbox_is_ordered_and_broadcast_copies() -> Result<(), WorkerError> {
        let mut worker = SharedWorker::new();
        let first = worker.connect()?;
        let second = worker.connect()?;
        worker.post_from_client(first, b"a".to_vec())?;
        worker.post_from_client(second, b"b".to_vec())?;
        assert_eq!(worker.recv_worker(), Some((first, b"a".to_vec())));
        assert_eq!(worker.recv_worker(), Some((second, b"b".to_vec())));
        assert!(matches!(
            worker.post_from_client(0, b"nope".to_vec()),
            Err(WorkerError::UnknownClient)
        ));

        worker.broadcast(b"all");
        let mut left = worker
            .recv_client(first)?
            .ok_or(WorkerError::UnknownClient)?;
        let right = worker
            .recv_client(second)?
            .ok_or(WorkerError::UnknownClient)?;
        left[0] = b'Z';
        assert_eq!(right, b"all");
        assert_eq!(worker.recv_client(first)?, None);
        Ok(())
    }
}
