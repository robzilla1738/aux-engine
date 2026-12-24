//! The embedder's delegate, called from threads of its own.
//!
//! A view's thread never waits for the delegate, so a delegate may call back
//! into its view, even blocking on the answer. Questions run apart from one
//! another — one that blocks waiting on another navigation does not hold up
//! the answer that navigation is waiting for — and a panicking callback is
//! caught so the view and later callbacks keep going.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use crate::contract::{
    AsyncViewDelegate, AuthChallenge, AuthDecision, ContextMenuRequest, CrashInfo,
    DownloadDecision, DownloadRequest, LoadEvent, NavigationDecision, NavigationId,
    NewWindowRequest, PageState, ReputationCheck, ReputationDecision,
};

/// Something the delegate is told.
pub(crate) enum Notice {
    Load(NavigationId, LoadEvent),
    PageState(PageState),
    NewWindow(NewWindowRequest),
    Responsive(bool),
    Crash(CrashInfo),
    ContextMenu(ContextMenuRequest),
}

/// Whether a navigation may go ahead, and if not why.
pub(crate) type Verdict = Result<(), &'static str>;

pub(crate) struct Callbacks {
    delegate: Arc<dyn AsyncViewDelegate>,
    notices: Sender<Notice>,
}

impl std::fmt::Debug for Callbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Callbacks").finish_non_exhaustive()
    }
}

impl Clone for Callbacks {
    fn clone(&self) -> Self {
        Self {
            delegate: Arc::clone(&self.delegate),
            notices: self.notices.clone(),
        }
    }
}

fn ask(delegate: &dyn AsyncViewDelegate, url: String) -> Verdict {
    let check = ReputationCheck { url };
    if delegate.on_url_reputation(&check) == ReputationDecision::Block {
        return Err("navigation blocked by reputation hook");
    }
    if delegate.on_navigation(&check.url) == NavigationDecision::Cancel {
        return Err("navigation cancelled by delegate");
    }
    Ok(())
}

fn tell(delegate: &dyn AsyncViewDelegate, notice: &Notice) {
    match notice {
        Notice::Load(navigation, event) => delegate.on_load(*navigation, event),
        Notice::PageState(state) => delegate.on_page_state(state),
        Notice::NewWindow(request) => delegate.on_new_window(request),
        Notice::Responsive(responsive) => delegate.on_responsive(*responsive),
        Notice::Crash(info) => delegate.on_crash(info),
        Notice::ContextMenu(request) => delegate.on_context_menu(request),
    }
}

/// Runs `work` on a worker thread and catches a panic escaping it.
fn run_apart(work: impl FnOnce() + Send + 'static) {
    let slot = Arc::new(std::sync::Mutex::new(Some(work)));
    let moved = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("ae-browser-question".to_owned())
        .spawn(move || {
            let work = moved.lock().ok().and_then(|mut guard| guard.take());
            if let Some(work) = work {
                let _ = catch_unwind(AssertUnwindSafe(work));
            }
        });
    if spawned.is_err()
        && let Some(work) = slot.lock().ok().and_then(|mut guard| guard.take())
    {
        // No worker could start: still answer the caller, catching a panic.
        let _ = catch_unwind(AssertUnwindSafe(work));
    }
}

impl Callbacks {
    /// Starts the notices thread. It ends once this handle and its clones are
    /// dropped and what was already queued has been delivered.
    pub(crate) fn start(delegate: Arc<dyn AsyncViewDelegate>) -> std::io::Result<Self> {
        let (notices, queued_notices) = channel::<Notice>();
        let listener = Arc::clone(&delegate);
        std::thread::Builder::new()
            .name("ae-browser-notices".to_owned())
            .spawn(move || {
                for notice in queued_notices {
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        tell(listener.as_ref(), &notice);
                    }));
                }
            })?;
        Ok(Self { delegate, notices })
    }

    pub(crate) fn notify(&self, notice: Notice) {
        // The thread ends only after this sender is gone.
        let _ = self.notices.send(notice);
    }

    /// Calls the delegate apart from the view, catching a panic.
    fn call_apart(&self, call: impl FnOnce(&dyn AsyncViewDelegate) + Send + 'static) {
        let delegate = Arc::clone(&self.delegate);
        run_apart(move || call(delegate.as_ref()));
    }

    /// Asks whether `url` may be loaded; `answer` gets the verdict.
    pub(crate) fn may_navigate(&self, url: String, answer: impl FnOnce(Verdict) + Send + 'static) {
        self.call_apart(move |delegate| {
            let verdict = catch_unwind(AssertUnwindSafe(|| ask(delegate, url)))
                .unwrap_or(Err("the delegate panicked"));
            answer(verdict);
        });
    }

    /// Asks whether a document download is accepted.
    pub(crate) fn download(&self, request: DownloadRequest) -> DownloadDecision {
        let (sender, receiver) = channel();
        self.call_apart(move |delegate| {
            let decision = catch_unwind(AssertUnwindSafe(|| delegate.on_download(&request)))
                .unwrap_or(DownloadDecision::Discard);
            let _ = sender.send(decision);
        });
        receiver.recv().unwrap_or(DownloadDecision::Discard)
    }

    /// Asks how to answer an HTTP authentication challenge.
    pub(crate) fn auth(&self, challenge: AuthChallenge) -> AuthDecision {
        let (sender, receiver) = channel();
        self.call_apart(move |delegate| {
            let decision =
                catch_unwind(AssertUnwindSafe(|| delegate.on_auth_challenge(&challenge)))
                    .unwrap_or(AuthDecision::Cancel);
            let _ = sender.send(decision);
        });
        receiver.recv().unwrap_or(AuthDecision::Cancel)
    }
}
