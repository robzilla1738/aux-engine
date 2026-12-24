//! Traversable session history, the Navigation API, and the back-forward cache.
//!
//! Spec: WHATWG HTML, session history and navigating across documents, and the
//! Navigation API. A fragment-only URL change is a same-document push.
//! `push_state` and `replace_state` stay on the current document and require
//! the same origin. A cross-document push freezes the document into the
//! back-forward cache when it has no unload listener and was not served
//! `no-store`. Traversing back to that entry restores the snapshot.
//! `pagehide` and `pageshow` record whether the document was persisted.
//! Replace and reload discard the current document instead of caching it,
//! because no session-history entry remains that can restore it.

use ae_url::{Url, UrlError};

const HISTORY_CAP: usize = 50;

/// Markup one tab keeps for instant back and forward restores (256 MiB). Past
/// it, the entries farthest from the current one load again instead.
const CACHED_MARKUP_BYTES: usize = 256 << 20;

/// Reasons a document must not enter the back-forward cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BfcachePolicy {
    /// The document has an `unload` listener.
    pub unload_listener: bool,
    /// The document was served with `Cache-Control: no-store`.
    pub no_store: bool,
}

impl BfcachePolicy {
    /// The document may be frozen into the back-forward cache.
    #[must_use]
    pub const fn eligible(self) -> bool {
        !self.unload_listener && !self.no_store
    }
}

/// Frozen document state restored by a back-forward cache hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSnapshot {
    /// Document body captured when the document was active.
    pub body: String,
    /// Horizontal scroll offset.
    pub scroll_x: i32,
    /// Vertical scroll offset.
    pub scroll_y: i32,
}

/// What the `navigate` event handler did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigateDisposition {
    /// The handler did not cancel the navigation.
    Allow,
    /// `preventDefault` on the `navigate` event.
    PreventDefault,
}

/// Navigation API history entry, without the cached document bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEntry {
    /// Stable key for `traverseTo`.
    pub key: u64,
    /// Changes when the entry is replaced.
    pub id: u64,
    /// Serialized URL.
    pub url: String,
    /// Same for every same-document entry of one document.
    pub document_id: u64,
    /// Index in [`SessionHistory::entries`].
    pub index: usize,
}

/// A session-history event already applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEvent {
    /// `navigate`.
    Navigate {
        /// `cancelable`.
        cancelable: bool,
        /// `navigationType`.
        navigation_type: NavigationType,
        /// Destination URL.
        destination_url: String,
        /// Destination shares the current document.
        same_document: bool,
        /// Destination entry key. Zero when the navigation was aborted before commit.
        key: u64,
    },
    /// `pagehide`.
    PageHide {
        /// The document was stored in the back-forward cache.
        persisted: bool,
        /// Document that was hidden.
        document_id: u64,
    },
    /// `pageshow`.
    PageShow {
        /// The document came from the back-forward cache.
        persisted: bool,
        /// Document that was shown.
        document_id: u64,
    },
}

/// `NavigationType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationType {
    /// `push`.
    Push,
    /// `replace`.
    Replace,
    /// `traverse`.
    Traverse,
    /// `reload`.
    Reload,
}

/// Result of a navigation after the `navigate` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryOutcome {
    /// `preventDefault` cancelled a cancelable navigation.
    Aborted,
    /// Same-document commit. The document was not unloaded.
    SameDocument {
        /// New current index.
        index: usize,
    },
    /// The destination document was restored from the back-forward cache.
    Restored {
        /// New current index.
        index: usize,
        /// Snapshot taken when that document was frozen.
        snapshot: DocumentSnapshot,
    },
    /// The session history entry is committed. The embedder must fetch `url`.
    Load {
        /// New current index.
        index: usize,
        /// URL to fetch.
        url: String,
    },
}

/// Failure of a session-history operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryError {
    /// The URL did not parse.
    Url(UrlError),
    /// There is no destination entry, or the load was not pending.
    InvalidState,
    /// `pushState` or `replaceState` targeted another origin.
    Security,
}

#[derive(Debug)]
struct ActiveDocument {
    snapshot: Option<DocumentSnapshot>,
    policy: BfcachePolicy,
}

#[derive(Debug)]
struct Entry {
    key: u64,
    id: u64,
    url: String,
    document_id: u64,
    cache: Option<DocumentSnapshot>,
    policy: BfcachePolicy,
}

/// One traversable navigable's session history.
#[derive(Debug)]
pub struct SessionHistory {
    entries: Vec<Entry>,
    index: usize,
    active: ActiveDocument,
    events: Vec<HistoryEvent>,
    next_key: u64,
    next_id: u64,
    next_document: u64,
}

impl SessionHistory {
    /// Starts at `url` with an active document.
    ///
    /// # Errors
    /// Returns [`HistoryError::Url`] when `url` does not parse.
    pub fn start(
        url: &str,
        snapshot: DocumentSnapshot,
        policy: BfcachePolicy,
    ) -> Result<Self, HistoryError> {
        let parsed = Url::parse(url).map_err(HistoryError::Url)?;
        let entry = Entry {
            key: 1,
            id: 1,
            url: parsed.href(),
            document_id: 1,
            cache: None,
            policy,
        };
        Ok(Self {
            entries: vec![entry],
            index: 0,
            active: ActiveDocument {
                snapshot: Some(snapshot),
                policy,
            },
            events: vec![HistoryEvent::PageShow {
                persisted: false,
                document_id: 1,
            }],
            next_key: 2,
            next_id: 2,
            next_document: 2,
        })
    }

    /// Navigation API entries, oldest first.
    #[must_use]
    pub fn entries(&self) -> Vec<NavigationEntry> {
        self.entries
            .iter()
            .enumerate()
            .map(|(index, entry)| Self::view(index, entry))
            .collect()
    }

    /// `navigation.currentEntry`.
    #[must_use]
    pub fn current(&self) -> NavigationEntry {
        Self::view(self.index, &self.entries[self.index])
    }

    /// `navigation.canGoBack`.
    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.index > 0
    }

    /// `navigation.canGoForward`.
    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Whether the current entry is still waiting for its document.
    #[must_use]
    pub const fn awaits_load(&self) -> bool {
        self.active.snapshot.is_none()
    }

    /// Names the URL the awaited document of the current entry really has, for
    /// example after a redirect.
    ///
    /// # Errors
    /// Returns [`HistoryError::Url`] when `url` does not parse, or
    /// [`HistoryError::InvalidState`] when no document is awaited.
    pub fn retarget_load(&mut self, url: &str) -> Result<HistoryOutcome, HistoryError> {
        if !self.awaits_load() {
            return Err(HistoryError::InvalidState);
        }
        let url = Url::parse(url).map_err(HistoryError::Url)?.href();
        self.entries[self.index].url.clone_from(&url);
        Ok(HistoryOutcome::Load {
            index: self.index,
            url,
        })
    }

    /// Whether moving `delta` entries stays on the current document.
    #[must_use]
    pub fn traversal_stays(&self, delta: isize) -> bool {
        signed_index(self.index, delta)
            .and_then(|index| self.entries.get(index))
            .is_some_and(|entry| entry.document_id == self.entries[self.index].document_id)
    }

    /// Whether navigating to `url` only changes the fragment of this document.
    #[must_use]
    pub fn navigation_stays(&self, url: &str) -> bool {
        match (self.current_url(), Url::parse(url)) {
            (Ok(current), Ok(next)) => fragment_change(&current, &next),
            _ => false,
        }
    }

    /// Events fired so far, in order.
    #[must_use]
    pub fn events(&self) -> &[HistoryEvent] {
        &self.events
    }

    /// The document id cached at `index`, if that entry is in the back-forward cache.
    #[must_use]
    pub fn cached_document(&self, index: usize) -> Option<u64> {
        self.entries
            .get(index)
            .and_then(|entry| entry.cache.as_ref().map(|_| entry.document_id))
    }

    /// `navigation.navigate`. A fragment-only change stays on this document.
    ///
    /// # Errors
    /// Returns [`HistoryError::Url`] when `url` does not parse.
    pub fn navigate(
        &mut self,
        url: &str,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        let next = Url::parse(url).map_err(HistoryError::Url)?;
        let current = self.current_url()?;
        if fragment_change(&current, &next) {
            Ok(self.same_document(next.href(), NavigationType::Push, disposition))
        } else {
            Ok(self.cross_document(next.href(), NavigationType::Push, disposition))
        }
    }

    /// `history.pushState`. The URL must be the same origin.
    ///
    /// # Errors
    /// Returns [`HistoryError::Security`] for another origin, or [`HistoryError::Url`].
    pub fn push_state(
        &mut self,
        url: &str,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        let next = self.same_origin_url(url)?;
        Ok(self.same_document(next, NavigationType::Push, disposition))
    }

    /// `history.replaceState`. The URL must be the same origin.
    ///
    /// # Errors
    /// Returns [`HistoryError::Security`] for another origin, or [`HistoryError::Url`].
    pub fn replace_state(
        &mut self,
        url: &str,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        let next = self.same_origin_url(url)?;
        Ok(self.same_document(next, NavigationType::Replace, disposition))
    }

    /// `navigation.back`.
    ///
    /// # Errors
    /// Returns [`HistoryError::InvalidState`] at the first entry.
    pub fn back(
        &mut self,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        self.traverse_by(-1, disposition)
    }

    /// `navigation.forward`.
    ///
    /// # Errors
    /// Returns [`HistoryError::InvalidState`] at the last entry.
    pub fn forward(
        &mut self,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        self.traverse_by(1, disposition)
    }

    /// `navigation.traverseTo`.
    ///
    /// # Errors
    /// Returns [`HistoryError::InvalidState`] when `key` is missing or current.
    pub fn traverse_to(
        &mut self,
        key: u64,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        let Some(index) = self.entries.iter().position(|entry| entry.key == key) else {
            return Err(HistoryError::InvalidState);
        };
        let delta = isize::try_from(index).unwrap_or(0) - isize::try_from(self.index).unwrap_or(0);
        if delta == 0 {
            return Err(HistoryError::InvalidState);
        }
        self.traverse_by(delta, disposition)
    }

    /// `navigation.reload`. The `navigate` event is not cancelable.
    ///
    /// # Errors
    /// Returns [`HistoryError::Url`] when the current URL no longer parses.
    pub fn reload(&mut self) -> Result<HistoryOutcome, HistoryError> {
        let url = self.entries[self.index].url.clone();
        self.note_navigate(false, NavigationType::Reload, &url, false, 0);
        self.discard_active();
        let document_id = self.allocate_document();
        let id = self.allocate_id();
        let policy = self.entries[self.index].policy;
        let entry = &mut self.entries[self.index];
        entry.id = id;
        entry.document_id = document_id;
        entry.cache = None;
        self.active = ActiveDocument {
            snapshot: None,
            policy,
        };
        Ok(HistoryOutcome::Load {
            index: self.index,
            url,
        })
    }

    /// Updates the live document snapshot of the currently active history entry
    /// so user edits and scroll position enter the back-forward cache on a
    /// subsequent cross-document navigation.
    pub fn update_active_snapshot(&mut self, snapshot: DocumentSnapshot) {
        if self.active.snapshot.is_some() {
            self.active.snapshot = Some(snapshot);
        }
    }

    /// Finishes a [`HistoryOutcome::Load`] with the fetched document.
    ///
    /// # Errors
    /// Returns [`HistoryError::InvalidState`] when the current document is already active.
    pub fn commit_load(
        &mut self,
        snapshot: DocumentSnapshot,
        policy: BfcachePolicy,
    ) -> Result<(), HistoryError> {
        if self.active.snapshot.is_some() {
            return Err(HistoryError::InvalidState);
        }
        let document_id = self.entries[self.index].document_id;
        self.entries[self.index].policy = policy;
        self.active = ActiveDocument {
            snapshot: Some(snapshot),
            policy,
        };
        self.events.push(HistoryEvent::PageShow {
            persisted: false,
            document_id,
        });
        Ok(())
    }

    fn cross_document(
        &mut self,
        url: String,
        navigation_type: NavigationType,
        disposition: NavigateDisposition,
    ) -> HistoryOutcome {
        self.note_navigate(true, navigation_type, &url, false, 0);
        if disposition == NavigateDisposition::PreventDefault {
            return HistoryOutcome::Aborted;
        }
        if navigation_type == NavigationType::Push {
            self.freeze_active();
        } else {
            self.discard_active();
        }
        if navigation_type == NavigationType::Push {
            self.truncate_forward();
            self.evict_oldest();
            let document_id = self.allocate_document();
            self.push_entry(url.clone(), document_id);
        } else {
            let document_id = self.allocate_document();
            let id = self.allocate_id();
            let entry = &mut self.entries[self.index];
            entry.id = id;
            entry.url.clone_from(&url);
            entry.document_id = document_id;
            entry.cache = None;
        }
        HistoryOutcome::Load {
            index: self.index,
            url,
        }
    }

    fn same_document(
        &mut self,
        url: String,
        navigation_type: NavigationType,
        disposition: NavigateDisposition,
    ) -> HistoryOutcome {
        self.note_navigate(true, navigation_type, &url, true, 0);
        if disposition == NavigateDisposition::PreventDefault {
            return HistoryOutcome::Aborted;
        }
        let document_id = self.entries[self.index].document_id;
        let policy = self.entries[self.index].policy;
        if navigation_type == NavigationType::Replace {
            let id = self.allocate_id();
            let entry = &mut self.entries[self.index];
            entry.id = id;
            entry.url = url;
        } else {
            self.truncate_forward();
            self.evict_oldest();
            let key = self.allocate_key();
            let id = self.allocate_id();
            self.entries.push(Entry {
                key,
                id,
                url,
                document_id,
                cache: None,
                policy,
            });
            self.index = self.entries.len() - 1;
        }
        HistoryOutcome::SameDocument { index: self.index }
    }

    fn traverse_by(
        &mut self,
        delta: isize,
        disposition: NavigateDisposition,
    ) -> Result<HistoryOutcome, HistoryError> {
        let Some(next_index) = signed_index(self.index, delta) else {
            return Err(HistoryError::InvalidState);
        };
        if next_index >= self.entries.len() {
            return Err(HistoryError::InvalidState);
        }
        let url = self.entries[next_index].url.clone();
        let key = self.entries[next_index].key;
        let same_document =
            self.entries[next_index].document_id == self.entries[self.index].document_id;
        self.note_navigate(true, NavigationType::Traverse, &url, same_document, key);
        if disposition == NavigateDisposition::PreventDefault {
            return Ok(HistoryOutcome::Aborted);
        }
        if same_document {
            self.index = next_index;
            return Ok(HistoryOutcome::SameDocument { index: self.index });
        }
        self.freeze_active();
        self.index = next_index;
        Ok(self.restore_or_load())
    }

    fn restore_or_load(&mut self) -> HistoryOutcome {
        if let Some(snapshot) = self.entries[self.index].cache.take() {
            let document_id = self.entries[self.index].document_id;
            let policy = self.entries[self.index].policy;
            self.active = ActiveDocument {
                snapshot: Some(snapshot.clone()),
                policy,
            };
            self.events.push(HistoryEvent::PageShow {
                persisted: true,
                document_id,
            });
            return HistoryOutcome::Restored {
                index: self.index,
                snapshot,
            };
        }
        let url = self.entries[self.index].url.clone();
        let document_id = self.allocate_document();
        self.entries[self.index].document_id = document_id;
        self.entries[self.index].id = self.allocate_id();
        self.active = ActiveDocument {
            snapshot: None,
            policy: self.entries[self.index].policy,
        };
        HistoryOutcome::Load {
            index: self.index,
            url,
        }
    }

    fn freeze_active(&mut self) -> bool {
        let document_id = self.entries[self.index].document_id;
        let eligible = self.active.policy.eligible();
        let snapshot = self.active.snapshot.take();
        let persisted = eligible && snapshot.is_some();
        if persisted {
            self.entries[self.index].cache = snapshot;
            self.trim_cache(CACHED_MARKUP_BYTES);
        }
        self.entries[self.index].policy = self.active.policy;
        self.events.push(HistoryEvent::PageHide {
            persisted,
            document_id,
        });
        persisted
    }

    /// Drops cached documents, farthest from the current entry first, until
    /// their markup fits `budget`.
    fn trim_cache(&mut self, budget: usize) {
        let size = |entry: &Entry| entry.cache.as_ref().map_or(0, |cache| cache.body.len());
        let mut total: usize = self.entries.iter().map(size).sum();
        while total > budget {
            let current = self.index;
            let Some(entry) = self
                .entries
                .iter_mut()
                .enumerate()
                .filter(|(_, entry)| entry.cache.is_some())
                .max_by_key(|(index, _)| index.abs_diff(current))
                .map(|(_, entry)| entry)
            else {
                return;
            };
            total = total.saturating_sub(size(entry));
            entry.cache = None;
        }
    }

    fn discard_active(&mut self) {
        let document_id = self.entries[self.index].document_id;
        self.active.snapshot = None;
        self.entries[self.index].cache = None;
        self.events.push(HistoryEvent::PageHide {
            persisted: false,
            document_id,
        });
    }

    fn push_entry(&mut self, url: String, document_id: u64) {
        let policy = BfcachePolicy {
            unload_listener: false,
            no_store: false,
        };
        let key = self.allocate_key();
        let id = self.allocate_id();
        self.entries.push(Entry {
            key,
            id,
            url,
            document_id,
            cache: None,
            policy,
        });
        self.index = self.entries.len() - 1;
        self.active = ActiveDocument {
            snapshot: None,
            policy,
        };
    }

    fn truncate_forward(&mut self) {
        self.entries.truncate(self.index + 1);
    }

    fn evict_oldest(&mut self) {
        if self.entries.len() < HISTORY_CAP {
            return;
        }
        self.entries.remove(0);
        self.index = self.index.saturating_sub(1);
    }

    fn note_navigate(
        &mut self,
        cancelable: bool,
        navigation_type: NavigationType,
        destination_url: &str,
        same_document: bool,
        key: u64,
    ) {
        self.events.push(HistoryEvent::Navigate {
            cancelable,
            navigation_type,
            destination_url: destination_url.to_owned(),
            same_document,
            key,
        });
    }

    fn same_origin_url(&self, url: &str) -> Result<String, HistoryError> {
        let next = Url::parse(url).map_err(HistoryError::Url)?;
        let current = self.current_url()?;
        if next.origin() != current.origin() {
            return Err(HistoryError::Security);
        }
        Ok(next.href())
    }

    fn current_url(&self) -> Result<Url, HistoryError> {
        Url::parse(&self.entries[self.index].url).map_err(HistoryError::Url)
    }

    fn view(index: usize, entry: &Entry) -> NavigationEntry {
        NavigationEntry {
            key: entry.key,
            id: entry.id,
            url: entry.url.clone(),
            document_id: entry.document_id,
            index,
        }
    }

    fn allocate_key(&mut self) -> u64 {
        let key = self.next_key;
        self.next_key = self.next_key.saturating_add(1);
        key
    }

    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn allocate_document(&mut self) -> u64 {
        let id = self.next_document;
        self.next_document = self.next_document.saturating_add(1);
        id
    }
}

fn fragment_change(current: &Url, next: &Url) -> bool {
    current.serialize(true) == next.serialize(true) && current.fragment() != next.fragment()
}

fn signed_index(index: usize, delta: isize) -> Option<usize> {
    let current = isize::try_from(index).ok()?;
    let next = current.checked_add(delta)?;
    usize::try_from(next).ok()
}

#[cfg(test)]
mod tests {
    use super::{
        BfcachePolicy, DocumentSnapshot, HistoryError, HistoryEvent, HistoryOutcome,
        NavigateDisposition, NavigationType, SessionHistory,
    };

    fn page(body: &str) -> DocumentSnapshot {
        DocumentSnapshot {
            body: body.to_owned(),
            scroll_x: 0,
            scroll_y: 0,
        }
    }

    fn eligible() -> BfcachePolicy {
        BfcachePolicy {
            unload_listener: false,
            no_store: false,
        }
    }

    fn blocked() -> BfcachePolicy {
        BfcachePolicy {
            unload_listener: true,
            no_store: false,
        }
    }

    #[test]
    fn cached_markup_is_bounded_and_dropped_entries_load_again() -> Result<(), HistoryError> {
        let mut history = SessionHistory::start("https://a.test/0", page("zero"), eligible())?;
        for index in 1..4 {
            let _ = history.navigate(
                &format!("https://a.test/{index}"),
                NavigateDisposition::Allow,
            )?;
            history.commit_load(page("body"), eligible())?;
        }
        history.trim_cache(8);
        assert_eq!(history.cached_document(0), None);
        assert!(history.cached_document(1).is_some());
        assert!(history.cached_document(2).is_some());

        for _ in 0..2 {
            assert!(!history.awaits_load());
            let _ = history.back(NavigateDisposition::Allow)?;
        }
        assert!(matches!(
            history.back(NavigateDisposition::Allow)?,
            HistoryOutcome::Load { index: 0, .. }
        ));
        assert!(history.awaits_load());
        let _ = history.retarget_load("https://a.test/moved")?;
        history.commit_load(page("again"), eligible())?;
        assert_eq!(history.current().url, "https://a.test/moved");
        assert_eq!(
            history.entries().len(),
            4,
            "a reloaded entry is not a new one"
        );
        assert!(history.retarget_load("https://a.test/x").is_err());
        Ok(())
    }

    #[test]
    fn push_caches_the_document_and_back_restores_it() -> Result<(), HistoryError> {
        let mut history = SessionHistory::start("https://example.com/a", page("a"), eligible())?;
        let outcome = history.navigate("https://example.com/b", NavigateDisposition::Allow)?;
        assert!(matches!(outcome, HistoryOutcome::Load { index: 1, .. }));
        assert_eq!(history.cached_document(0), Some(1));
        assert!(matches!(
            history.events().last(),
            Some(HistoryEvent::PageHide {
                persisted: true,
                document_id: 1
            })
        ));
        history.commit_load(page("b"), eligible())?;
        let restored = history.back(NavigateDisposition::Allow)?;
        let HistoryOutcome::Restored { index: 0, snapshot } = restored else {
            return Err(HistoryError::InvalidState);
        };
        assert_eq!(snapshot.body, "a");
        assert!(history.events().iter().any(|event| {
            matches!(
                event,
                HistoryEvent::PageShow {
                    persisted: true,
                    document_id: 1
                }
            )
        }));
        let forward = history.forward(NavigateDisposition::Allow)?;
        let HistoryOutcome::Restored { index: 1, snapshot } = forward else {
            return Err(HistoryError::InvalidState);
        };
        assert_eq!(snapshot.body, "b");
        assert!(!history.can_go_forward());
        Ok(())
    }

    #[test]
    fn unload_listener_and_cancel_do_not_restore() -> Result<(), HistoryError> {
        let mut history = SessionHistory::start("https://example.com/a", page("a"), blocked())?;
        history.navigate("https://example.com/b", NavigateDisposition::Allow)?;
        assert_eq!(history.cached_document(0), None);
        assert!(matches!(
            history
                .events()
                .iter()
                .rev()
                .find(|event| { matches!(event, HistoryEvent::PageHide { .. }) }),
            Some(HistoryEvent::PageHide {
                persisted: false,
                ..
            })
        ));
        history.commit_load(page("b"), eligible())?;
        let reloaded = history.back(NavigateDisposition::Allow)?;
        assert!(matches!(reloaded, HistoryOutcome::Load { index: 0, .. }));
        assert_eq!(
            history.back(NavigateDisposition::Allow),
            Err(HistoryError::InvalidState)
        );

        let mut history = SessionHistory::start("https://example.com/a", page("a"), eligible())?;
        let aborted =
            history.navigate("https://example.com/b", NavigateDisposition::PreventDefault)?;
        assert_eq!(aborted, HistoryOutcome::Aborted);
        assert_eq!(history.current().url, "https://example.com/a");
        assert_eq!(history.entries().len(), 1);
        assert!(
            history
                .push_state("https://evil.test/x", NavigateDisposition::Allow)
                .is_err()
        );
        let fragment =
            history.navigate("https://example.com/a#part", NavigateDisposition::Allow)?;
        assert!(matches!(
            fragment,
            HistoryOutcome::SameDocument { index: 1 }
        ));
        assert_eq!(
            history.current().document_id,
            history.entries()[0].document_id
        );
        let key = history.entries()[0].key;
        assert_eq!(
            history.traverse_to(history.current().key, NavigateDisposition::Allow),
            Err(HistoryError::InvalidState)
        );
        let back = history.traverse_to(key, NavigateDisposition::PreventDefault)?;
        assert_eq!(back, HistoryOutcome::Aborted);
        assert_eq!(history.current().index, 1);
        Ok(())
    }

    #[test]
    fn replace_and_reload_discard_instead_of_caching() -> Result<(), HistoryError> {
        let mut history = SessionHistory::start("https://example.com/a", page("a"), eligible())?;
        let replaced = history.navigate("https://example.com/b", NavigateDisposition::Allow);
        let _ = replaced?;
        history.commit_load(page("b"), eligible())?;
        history.back(NavigateDisposition::Allow)?;
        let outcome =
            history.replace_state("https://example.com/a/changed", NavigateDisposition::Allow)?;
        assert!(matches!(outcome, HistoryOutcome::SameDocument { index: 0 }));
        assert_eq!(history.current().url, "https://example.com/a/changed");
        assert_eq!(history.entries().len(), 2);
        let before = history.current().key;
        let load = history.reload()?;
        assert!(matches!(load, HistoryOutcome::Load { index: 0, .. }));
        assert_eq!(history.current().key, before);
        assert_ne!(history.current().document_id, 1);
        assert!(matches!(
            history
                .events()
                .iter()
                .rev()
                .find(|event| matches!(event, HistoryEvent::PageHide { .. })),
            Some(HistoryEvent::PageHide {
                persisted: false,
                ..
            })
        ));
        assert!(matches!(
            history
                .events()
                .iter()
                .rev()
                .find(|event| matches!(event, HistoryEvent::Navigate { .. })),
            Some(HistoryEvent::Navigate {
                cancelable: false,
                navigation_type: NavigationType::Reload,
                ..
            })
        ));
        Ok(())
    }
}
