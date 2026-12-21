//! Service worker registration, lifecycle, claim, messaging, and fetch
//! interception.
//!
//! Spec: WHATWG Service Workers §4.2 (registration lifecycle: installed,
//! activating, activated, redundant), §4.4 (`skipWaiting`, `clients.claim`),
//! §4.5 (`unregister`), §6.4 (`Client.postMessage`), and §5.2
//! (`Cache`/fetch interception).
//!
//! `claim` marks clients that already exist and whose URL is inside the scope.
//! A client added later stays unclaimed until the next `claim`. Interception
//! returns a recorded response only for a claimed client and an exact method
//! and URL inside the scope.

use std::collections::{BTreeMap, VecDeque};

use ae_storage::{Graph, NodeId};

use crate::error::WorkerError;
use crate::message::{decode_clone, encode_clone};

/// Lifecycle of one registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// Installed/waiting, not yet allowed to claim clients.
    Installed,
    /// Activation started and waiting for activation to finish.
    Activating,
    /// Allowed to claim, intercept, and message clients.
    Activated,
    /// Unregistered; it can no longer claim, intercept, or receive messages.
    Redundant,
}

/// Response bytes recorded for one exact request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedResponse {
    /// HTTP status in `100..=599`.
    pub status: u16,
    /// Response body. It is not shortened to fit a quota in this mailbox.
    pub body: Vec<u8>,
}

#[derive(Debug)]
struct Client {
    url: String,
    claimed: bool,
}

/// One service worker registration and its controlled clients.
#[derive(Debug)]
pub struct ServiceWorker {
    scope: String,
    state: ServiceState,
    next_id: u64,
    clients: BTreeMap<u64, Client>,
    routes: BTreeMap<(String, String), RecordedResponse>,
    worker_inbox: VecDeque<(u64, Vec<u8>)>,
    client_inboxes: BTreeMap<u64, VecDeque<Vec<u8>>>,
}

impl ServiceWorker {
    /// Installed registration for `scope`.
    ///
    /// A URL is inside the scope when it equals the scope or starts with the
    /// scope followed by `/`. A scope that already ends in `/` is a prefix.
    ///
    /// # Errors
    /// Returns [`WorkerError::InvalidScope`] when `scope` is empty or contains NUL.
    pub fn new(scope: &str) -> Result<Self, WorkerError> {
        if scope.is_empty() || scope.as_bytes().contains(&0) {
            return Err(WorkerError::InvalidScope);
        }
        Ok(Self {
            scope: scope.to_owned(),
            state: ServiceState::Installed,
            next_id: 1,
            clients: BTreeMap::new(),
            routes: BTreeMap::new(),
            worker_inbox: VecDeque::new(),
            client_inboxes: BTreeMap::new(),
        })
    }

    /// Current lifecycle state.
    #[must_use]
    pub const fn state(&self) -> ServiceState {
        self.state
    }

    /// Scope string supplied at construction.
    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// Moves an installed worker to [`ServiceState::Activated`].
    ///
    /// Calling this again leaves an active worker activated. A redundant
    /// worker stays redundant.
    pub const fn activate(&mut self) {
        if !matches!(self.state, ServiceState::Redundant) {
            self.state = ServiceState::Activated;
        }
    }

    /// Starts activation (`install`/`activate` event steps).
    ///
    /// Spec: WHATWG Service Workers §4.2.3 (Activate algorithm).
    ///
    /// # Errors
    /// Returns [`WorkerError::Redundant`] after unregistration or
    /// [`WorkerError::WrongState`] when the worker is not installed.
    pub const fn start_activating(&mut self) -> Result<(), WorkerError> {
        match self.state {
            ServiceState::Installed => {
                self.state = ServiceState::Activating;
                Ok(())
            }
            ServiceState::Redundant => Err(WorkerError::Redundant),
            _ => Err(WorkerError::WrongState),
        }
    }

    /// Completes activation from [`ServiceState::Activating`].
    ///
    /// # Errors
    /// Returns [`WorkerError::Redundant`] or [`WorkerError::WrongState`].
    pub const fn finish_activate(&mut self) -> Result<(), WorkerError> {
        match self.state {
            ServiceState::Activating => {
                self.state = ServiceState::Activated;
                Ok(())
            }
            ServiceState::Redundant => Err(WorkerError::Redundant),
            _ => Err(WorkerError::WrongState),
        }
    }

    /// `skipWaiting()`: activates a waiting worker without waiting for old
    /// clients to leave.
    ///
    /// Spec: WHATWG Service Workers §4.4.1 (`skipWaiting`).
    ///
    /// # Errors
    /// Returns [`WorkerError::Redundant`] or [`WorkerError::WrongState`].
    pub const fn skip_waiting(&mut self) -> Result<(), WorkerError> {
        match self.state {
            ServiceState::Installed | ServiceState::Activating => {
                self.state = ServiceState::Activated;
                Ok(())
            }
            ServiceState::Redundant => Err(WorkerError::Redundant),
            ServiceState::Activated => Err(WorkerError::WrongState),
        }
    }

    /// Unregisters the worker and moves it to [`ServiceState::Redundant`],
    /// dropping routes and queued messages.
    ///
    /// Spec: WHATWG Service Workers §4.5 (`unregister`).
    pub fn unregister(&mut self) {
        self.state = ServiceState::Redundant;
        self.routes.clear();
        self.client_inboxes.clear();
        self.worker_inbox.clear();
        for client in self.clients.values_mut() {
            client.claimed = false;
        }
    }

    /// Adds an unclaimed client. Claim does not apply to clients added later
    /// until it is called again.
    ///
    /// # Errors
    /// Returns [`WorkerError::InvalidRequest`] when `url` is empty or contains
    /// NUL, and [`WorkerError::Overflow`] when the id counter is exhausted.
    pub fn add_client(&mut self, url: &str) -> Result<u64, WorkerError> {
        if url.is_empty() || url.as_bytes().contains(&0) {
            return Err(WorkerError::InvalidRequest);
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(WorkerError::Overflow)?;
        self.clients.insert(
            id,
            Client {
                url: url.to_owned(),
                claimed: false,
            },
        );
        Ok(id)
    }

    /// Whether `client` is currently claimed.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when the id was not added.
    pub fn is_claimed(&self, client: u64) -> Result<bool, WorkerError> {
        self.clients
            .get(&client)
            .map(|client| client.claimed)
            .ok_or(WorkerError::UnknownClient)
    }

    /// Claims every existing in-scope client.
    ///
    /// # Errors
    /// Returns [`WorkerError::NotActivated`] before [`Self::activate`].
    pub fn claim(&mut self) -> Result<Vec<u64>, WorkerError> {
        if self.state == ServiceState::Redundant {
            return Err(WorkerError::Redundant);
        }
        if self.state != ServiceState::Activated {
            return Err(WorkerError::NotActivated);
        }
        let mut claimed = Vec::new();
        for (id, client) in &mut self.clients {
            if !client.claimed && in_scope(&self.scope, &client.url) {
                client.claimed = true;
                claimed.push(*id);
            }
        }
        Ok(claimed)
    }

    /// Structured-clones a client message onto the service worker inbox.
    ///
    /// Spec: WHATWG Service Workers §6.4 (`Client.postMessage`) and HTML §9.5.
    ///
    /// # Errors
    /// Returns [`WorkerError::Redundant`], [`WorkerError::NotActivated`],
    /// [`WorkerError::UnknownClient`] for an absent or unclaimed client, or
    /// [`WorkerError::DataClone`].
    pub fn post_message_to_worker(
        &mut self,
        client: u64,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.state == ServiceState::Redundant {
            return Err(WorkerError::Redundant);
        }
        if self.state != ServiceState::Activated {
            return Err(WorkerError::NotActivated);
        }
        let Some(record) = self.clients.get(&client) else {
            return Err(WorkerError::UnknownClient);
        };
        if !record.claimed || !in_scope(&self.scope, &record.url) {
            return Err(WorkerError::UnknownClient);
        }
        let bytes = encode_clone(source, root, transfer)?;
        self.worker_inbox.push_back((client, bytes));
        Ok(())
    }

    /// Deserializes the next cloned message for the service worker.
    ///
    /// # Errors
    /// Returns [`WorkerError::DataClone`] when the queued bytes are not a
    /// structured-clone record.
    pub fn recv_worker_message(&mut self) -> Result<Option<(u64, Graph, NodeId)>, WorkerError> {
        match self.worker_inbox.pop_front() {
            Some((client, bytes)) => {
                let (graph, root) = decode_clone(&bytes)?;
                Ok(Some((client, graph, root)))
            }
            None => Ok(None),
        }
    }

    /// Structured-clones a message from the service worker to a claimed client.
    ///
    /// Spec: WHATWG Service Workers §6.4 (`Client.postMessage`).
    ///
    /// # Errors
    /// Returns [`WorkerError::Redundant`], [`WorkerError::NotActivated`],
    /// [`WorkerError::UnknownClient`] for an absent or unclaimed client, or
    /// [`WorkerError::DataClone`].
    pub fn post_message_to_client(
        &mut self,
        client: u64,
        source: &mut Graph,
        root: NodeId,
        transfer: &[NodeId],
    ) -> Result<(), WorkerError> {
        if self.state == ServiceState::Redundant {
            return Err(WorkerError::Redundant);
        }
        if self.state != ServiceState::Activated {
            return Err(WorkerError::NotActivated);
        }
        let Some(record) = self.clients.get(&client) else {
            return Err(WorkerError::UnknownClient);
        };
        if !record.claimed || !in_scope(&self.scope, &record.url) {
            return Err(WorkerError::UnknownClient);
        }
        let bytes = encode_clone(source, root, transfer)?;
        let queue = self.client_inboxes.entry(client).or_default();
        queue.push_back(bytes);
        Ok(())
    }

    /// Deserializes the next cloned message for `client`.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] or [`WorkerError::DataClone`].
    pub fn recv_client_message(
        &mut self,
        client: u64,
    ) -> Result<Option<(Graph, NodeId)>, WorkerError> {
        if !self.clients.contains_key(&client) {
            return Err(WorkerError::UnknownClient);
        }
        let Some(queue) = self.client_inboxes.get_mut(&client) else {
            return Ok(None);
        };
        match queue.pop_front() {
            Some(bytes) => decode_clone(&bytes).map(Some),
            None => Ok(None),
        }
    }

    /// Records `response` for an exact method and URL, replacing a previous one.
    ///
    /// # Errors
    /// Returns [`WorkerError::InvalidRequest`] or [`WorkerError::InvalidStatus`].
    /// A bad status does not replace a previous record.
    pub fn record(
        &mut self,
        method: &str,
        url: &str,
        response: RecordedResponse,
    ) -> Result<(), WorkerError> {
        if method.is_empty() || url.is_empty() || method.contains('\0') || url.contains('\0') {
            return Err(WorkerError::InvalidRequest);
        }
        if !(100..=599).contains(&response.status) {
            return Err(WorkerError::InvalidStatus);
        }
        self.routes
            .insert((method.to_owned(), url.to_owned()), response);
        Ok(())
    }

    /// Returns the recorded response for a claimed in-scope client.
    ///
    /// An unclaimed client, a URL outside the scope, or a missing route is
    /// `Ok(None)`. The recorded body is cloned.
    ///
    /// # Errors
    /// Returns [`WorkerError::UnknownClient`] when `client` was not added.
    pub fn intercept(
        &self,
        client: u64,
        method: &str,
        url: &str,
    ) -> Result<Option<RecordedResponse>, WorkerError> {
        let client = self
            .clients
            .get(&client)
            .ok_or(WorkerError::UnknownClient)?;
        if self.state != ServiceState::Activated
            || !client.claimed
            || !in_scope(&self.scope, &client.url)
            || !in_scope(&self.scope, url)
        {
            return Ok(None);
        }
        Ok(self
            .routes
            .get(&(method.to_owned(), url.to_owned()))
            .cloned())
    }
}

fn in_scope(scope: &str, url: &str) -> bool {
    if scope.ends_with('/') {
        url.starts_with(scope)
    } else {
        url == scope
            || url
                .strip_prefix(scope)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_after_activate_intercepts_only_claimed_clients() -> Result<(), WorkerError> {
        let mut worker = ServiceWorker::new("https://example.test/app/")?;
        assert_eq!(worker.state(), ServiceState::Installed);
        let page = worker.add_client("https://example.test/app/index.html")?;
        let foreign = worker.add_client("https://other.test/")?;
        assert!(matches!(worker.claim(), Err(WorkerError::NotActivated)));
        worker.activate();
        assert_eq!(worker.state(), ServiceState::Activated);
        assert_eq!(worker.claim()?, vec![page]);
        assert!(worker.is_claimed(page)?);
        assert!(!worker.is_claimed(foreign)?);

        let response = RecordedResponse {
            status: 200,
            body: b"ok".to_vec(),
        };
        worker.record("GET", "https://example.test/app/index.html", response)?;
        let hit = worker
            .intercept(page, "GET", "https://example.test/app/index.html")?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(hit.body, b"ok");
        assert_eq!(hit.status, 200);
        assert!(
            worker
                .intercept(page, "POST", "https://example.test/app/index.html")?
                .is_none()
        );
        assert!(
            worker
                .intercept(foreign, "GET", "https://example.test/app/index.html")?
                .is_none()
        );

        let late = worker.add_client("https://example.test/app/next.html")?;
        assert!(!worker.is_claimed(late)?);
        assert!(
            worker
                .intercept(late, "GET", "https://example.test/app/index.html")?
                .is_none()
        );
        assert_eq!(worker.claim()?, vec![late]);
        assert!(
            worker
                .intercept(late, "GET", "https://example.test/app/index.html")?
                .is_some()
        );

        let bad = RecordedResponse {
            status: 99,
            body: b"no".to_vec(),
        };
        assert!(matches!(
            worker.record("GET", "https://example.test/app/index.html", bad),
            Err(WorkerError::InvalidStatus)
        ));
        let still = worker
            .intercept(page, "GET", "https://example.test/app/index.html")?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(still.body, b"ok");
        Ok(())
    }

    #[test]
    fn lifecycle_messaging_transfer_and_unregister_follow_service_worker_steps()
    -> Result<(), WorkerError> {
        use ae_storage::{Graph, ValueNode};

        let mut worker = ServiceWorker::new("https://example.test/app/")?;
        assert!(matches!(
            worker.finish_activate(),
            Err(WorkerError::WrongState)
        ));
        worker.start_activating()?;
        assert_eq!(worker.state(), ServiceState::Activating);
        assert!(matches!(
            worker.start_activating(),
            Err(WorkerError::WrongState)
        ));
        worker.finish_activate()?;
        assert_eq!(worker.state(), ServiceState::Activated);
        let page = worker.add_client("https://example.test/app/index.html")?;
        assert_eq!(worker.claim()?, vec![page]);

        let mut graph = Graph::new();
        let buffer = graph.push(ValueNode::ArrayBuffer {
            bytes: b"hello".to_vec(),
            detached: false,
        });
        worker.post_message_to_worker(page, &mut graph, buffer, &[buffer])?;
        assert_eq!(
            graph.get(buffer),
            Some(&ValueNode::ArrayBuffer {
                bytes: Vec::new(),
                detached: true,
            })
        );
        let (sender, received, root) = worker
            .recv_worker_message()?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(sender, page);
        assert_eq!(
            received.get(root),
            Some(&ValueNode::ArrayBuffer {
                bytes: b"hello".to_vec(),
                detached: false,
            })
        );

        let mut reply = Graph::new();
        let buffer = reply.push(ValueNode::ArrayBuffer {
            bytes: b"world".to_vec(),
            detached: false,
        });
        worker.post_message_to_client(page, &mut reply, buffer, &[buffer])?;
        let (received, root) = worker
            .recv_client_message(page)?
            .ok_or(WorkerError::UnknownClient)?;
        assert_eq!(
            received.get(root),
            Some(&ValueNode::ArrayBuffer {
                bytes: b"world".to_vec(),
                detached: false,
            })
        );

        let late = worker.add_client("https://example.test/app/late.html")?;
        let mut small = Graph::new();
        let root = small.push(ValueNode::Boolean(true));
        assert!(matches!(
            worker.post_message_to_worker(late, &mut small, root, &[]),
            Err(WorkerError::UnknownClient)
        ));

        worker.unregister();
        assert_eq!(worker.state(), ServiceState::Redundant);
        assert!(matches!(worker.claim(), Err(WorkerError::Redundant)));
        assert!(matches!(
            worker.start_activating(),
            Err(WorkerError::Redundant)
        ));
        assert!(
            worker
                .intercept(page, "GET", "https://example.test/app/index.html")?
                .is_none()
        );
        let mut skipped = ServiceWorker::new("https://example.test/")?;
        skipped.skip_waiting()?;
        assert_eq!(skipped.state(), ServiceState::Activated);
        Ok(())
    }
}
