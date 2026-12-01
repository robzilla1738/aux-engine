//! Service worker registration, claim, and fetch interception.
//!
//! `claim` marks clients that already exist and whose URL is inside the scope.
//! A client added later stays unclaimed until the next `claim`. Interception
//! returns a recorded response only for a claimed client and an exact method
//! and URL inside the scope.

use std::collections::BTreeMap;

use crate::error::WorkerError;

/// Lifecycle of one registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// Installed, not yet allowed to claim clients.
    Installed,
    /// Allowed to claim and intercept.
    Activated,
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
    /// Calling this again leaves the worker activated.
    pub const fn activate(&mut self) {
        self.state = ServiceState::Activated;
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
        if !client.claimed || !in_scope(&self.scope, &client.url) || !in_scope(&self.scope, url) {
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
}
