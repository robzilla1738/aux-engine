//! The embedder's delegate, called from threads of its own.
//!
//! A view's thread never waits for the delegate, so a delegate may call back
//! into its view, even blocking on the answer. Questions have a thread apart
//! from notifications, so a notification handler may also start a navigation
//! and wait for it, which asks a question.

use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};

use crate::contract::{
    AsyncViewDelegate, CrashInfo, LoadEvent, NavigationDecision, NavigationId, NewWindowRequest,
    PageState, ReputationCheck, ReputationDecision,
};

/// Something the delegate is told.
pub(crate) enum Notice {
    Load(NavigationId, LoadEvent),
    PageState(PageState),
    NewWindow(NewWindowRequest),
    Responsive(bool),
    Crash(CrashInfo),
}

/// Whether a navigation may go ahead, and if not why.
pub(crate) type Verdict = Result<(), &'static str>;

struct Question {
    url: String,
    answer: Box<dyn FnOnce(Verdict) + Send>,
}

#[derive(Debug)]
pub(crate) struct Callbacks {
    notices: Sender<Notice>,
    questions: Sender<Question>,
}

impl std::fmt::Debug for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Question").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notice").finish_non_exhaustive()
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
    }
}

impl Callbacks {
    /// Starts the two threads. They end once this handle is dropped and what
    /// was already queued has been delivered.
    pub(crate) fn start(delegate: Arc<dyn AsyncViewDelegate>) -> std::io::Result<Self> {
        let (notices, queued_notices) = channel::<Notice>();
        let (questions, queued_questions) = channel::<Question>();
        let listener = Arc::clone(&delegate);
        std::thread::Builder::new()
            .name("ae-browser-notices".to_owned())
            .spawn(move || {
                for notice in queued_notices {
                    tell(listener.as_ref(), &notice);
                }
            })?;
        std::thread::Builder::new()
            .name("ae-browser-questions".to_owned())
            .spawn(move || {
                for Question { url, answer } in queued_questions {
                    answer(ask(delegate.as_ref(), url));
                }
            })?;
        Ok(Self { notices, questions })
    }

    pub(crate) fn notify(&self, notice: Notice) {
        // The thread ends only after this sender is gone.
        let _ = self.notices.send(notice);
    }

    /// Asks whether `url` may be loaded; `answer` gets the verdict.
    pub(crate) fn may_navigate(&self, url: String, answer: impl FnOnce(Verdict) + Send + 'static) {
        let _ = self.questions.send(Question {
            url,
            answer: Box::new(answer),
        });
    }
}
