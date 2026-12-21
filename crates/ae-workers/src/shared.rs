//! Shared worker mailbox. Clients have private queues and one worker inbox.
//!
//! Spec: WHATWG HTML §10.4 (`SharedWorker`, `SharedWorkerGlobalScope`,
//! `connect`, `close`). Each connection has a private port queue; the worker
//! inbox carries `(client id, message)` pairs so replies can be routed.

use std::collections::{BTreeMap, VecDeque};

use ae_storage::{Graph, NodeId};

use crate::error::WorkerError;
use crate::message::{decode_clone, encode_clone};

/// One worker inbox plus a queue for each connected client.
#[derive(Debug)]
pub struct SharedWorker {
    next_id: u64,
    clients: BTreeMap<u64, VecDeque<Vec<u8>>>,
    inbox: VecDeque<(u64, Vec<u8>)>,
    terminated: bool,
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
            terminated: false,
        }
    }

    /// Whether [`Self::terminate`] has been called.
    #[must_use]
    pub const fn is_terminated(&self) -> bool {
        self.terminated
    }

    /// Terminates the worker, disconnecting every client and discarding
    /// queued messages.
    ///
    /// Spec: WHATWG HTML §10.4.4 (`SharedWorkerGlobalScope` close/terminate).
    pub fn terminate(&mut self) {
        self.terminated = true;
        self.clients.clear();
        self.inbox.clear();
    }

    /// Connects a client and returns its id.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`] after termination, or
    /// [`WorkerError::Overflow`] when the id counter is exhausted.
    pub fn connect(&mut self) -> Result<u64, WorkerError> {
        if self.terminated {
            return Err(WorkerError::Closed);
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(WorkerError::Overflow)?;
        self.clients.insert(id, VecDeque::new());
        Ok(id)
    }

    /// Disconnects one client and drops its pending queue.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` is not connected.
    pub fn disconnect(&mut self, client: u64) -> Result<(), WorkerError> {
        if self.clients.remove(&client).is_none() {
            return Err(WorkerError::UnknownClient);
        }
        self.inbox.retain(|(sender, _)| *sender != client);
        Ok(())
    }

    /// Queues `body` on the worker inbox, tagged with `client`.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` is not connected.
    pub fn post_from_client(&mut self, client: u64, body: Vec<u8>) -> Result<(), WorkerError> {
        if self.terminated {
            return Err(WorkerError::Closed);
        }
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
        if self.terminated {
            return Err(WorkerError::Closed);
        }
        let queue = self
            .clients
            .get_mut(&client)
            .ok_or(WorkerError::UnknownClient)?;
        queue.push_back(body);
        Ok(())
    }

    /// Structured-clones `root` from `client` onto the worker inbox.
    ///
    /// Spec: WHATWG HTML §9.5 and §10.4 (`SharedWorker` message ports).
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`], [`WorkerError::UnknownClient`], or
    /// [`WorkerError::DataClone`].
    pub fn post_clone_from_client(
        &mut self,
        client: u64,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.terminated {
            return Err(WorkerError::Closed);
        }
        if !self.clients.contains_key(&client) {
            return Err(WorkerError::UnknownClient);
        }
        let bytes = encode_clone(source, root, transfer)?;
        self.inbox.push_back((client, bytes));
        Ok(())
    }

    /// Structured-clones `root` from the worker to one client queue.
    ///
    /// # Errors
    /// Returns [`WorkerError::Closed`], [`WorkerError::UnknownClient`], or
    /// [`WorkerError::DataClone`].
    pub fn post_clone_to_client(
        &mut self,
        client: u64,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.terminated {
            return Err(WorkerError::Closed);
        }
        if !self.clients.contains_key(&client) {
            return Err(WorkerError::UnknownClient);
        }
        let bytes = encode_clone(source, root, transfer)?;
        let queue = self
            .clients
            .get_mut(&client)
            .ok_or(WorkerError::UnknownClient)?;
        queue.push_back(bytes);
        Ok(())
    }

    /// Deserializes the next cloned inbox message.
    ///
    /// # Errors
    /// Returns [`WorkerError::DataClone`] when the queued bytes are not a
    /// structured-clone record.
    pub fn recv_clone_worker(&mut self) -> Result<Option<(u64, Graph, NodeId)>, WorkerError> {
        match self.inbox.pop_front() {
            Some((client, bytes)) => {
                let (graph, root) = decode_clone(&bytes)?;
                Ok(Some((client, graph, root)))
            }
            None => Ok(None),
        }
    }

    /// Deserializes the next cloned message for `client`.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] or [`WorkerError::DataClone`].
    pub fn recv_clone_client(
        &mut self,
        client: u64,
    ) -> Result<Option<(Graph, NodeId)>, WorkerError> {
        let queue = self
            .clients
            .get_mut(&client)
            .ok_or(WorkerError::UnknownClient)?;
        match queue.pop_front() {
            Some(bytes) => decode_clone(&bytes).map(Some),
            None => Ok(None),
        }
    }

    /// Queues a separate copy of `body` for every connected client.
    pub fn broadcast(&mut self, body: &[u8]) {
        if self.terminated {
            return;
        }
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

    #[test]
    fn shared_clone_transfer_disconnect_and_terminate_close_queues() -> Result<(), WorkerError> {
        use ae_storage::{Graph, ValueNode};

        let mut worker = SharedWorker::new();
        let first = worker.connect()?;
        let second = worker.connect()?;
        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: b"shared".to_vec(),
            detached: false,
        });
        worker.post_clone_from_client(first, &mut graph, buffer, &[buffer])?;
        let (sender, received, root) = worker
            .recv_clone_worker()?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(sender, first);
        assert_eq!(
            received.get(root),
            Some(&ValueNode::ArrayBuffer {
                bytes: b"shared".to_vec(),
                detached: false,
            })
        );
        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: b"reply".to_vec(),
            detached: false,
        });
        worker.post_clone_to_client(second, &mut graph, buffer, &[buffer])?;
        let (reply, root) = worker
            .recv_clone_client(second)?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(
            reply.get(root),
            Some(&ValueNode::ArrayBuffer {
                bytes: b"reply".to_vec(),
                detached: false,
            })
        );

        worker.post_to_client(first, b"pending".to_vec())?;
        worker.disconnect(first)?;
        assert!(matches!(
            worker.recv_client(first),
            Err(WorkerError::UnknownClient)
        ));
        assert!(matches!(
            worker.disconnect(first),
            Err(WorkerError::UnknownClient)
        ));

        worker.terminate();
        assert!(worker.is_terminated());
        assert!(matches!(worker.connect(), Err(WorkerError::Closed)));
        assert!(matches!(
            worker.post_from_client(second, b"late".to_vec()),
            Err(WorkerError::Closed)
        ));
        assert_eq!(worker.recv_worker(), None);
        Ok(())
    }
}
