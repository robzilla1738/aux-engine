//! What one renderer process may have the browser hold for it at once, however
//! many documents it shows and whatever it names its loads.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What is counted against a renderer.
#[derive(Debug, Clone, Copy)]
pub(super) enum Resource {
    /// Loads held at all, waiting ones included. One past this is refused.
    Live,
    /// Loads on the network. One past this waits its turn.
    Active,
    /// Request bodies still being read from their pipes.
    Body,
    /// Request body bytes held for loads that are not over.
    BodyBytes,
}

impl Resource {
    const fn limit(self) -> usize {
        match self {
            Self::Live => 4096,
            Self::Active => 256,
            Self::Body => 64,
            Self::BodyBytes => 256 * 1024 * 1024,
        }
    }
}

/// The counts of one renderer process, shared by the endpoints of its documents.
#[derive(Debug, Default)]
pub(crate) struct RendererBudget {
    used: [AtomicUsize; 4],
}

impl RendererBudget {
    /// Counts `amount` of `resource` until the returned hold is dropped, or
    /// nothing if that would pass the limit.
    pub(super) fn take(self: &Arc<Self>, resource: Resource, amount: usize) -> Option<Held> {
        let mut held = Held {
            budget: Arc::clone(self),
            resource,
            amount: 0,
        };
        held.grow(amount).then_some(held)
    }
}

/// A share of a budget, returned when dropped.
#[derive(Debug)]
pub(super) struct Held {
    budget: Arc<RendererBudget>,
    resource: Resource,
    amount: usize,
}

impl Held {
    /// Adds `more` to the share, unless that would pass the limit.
    pub(super) fn grow(&mut self, more: usize) -> bool {
        let limit = self.resource.limit();
        let taken = self.budget.used[self.resource as usize]
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(more).filter(|total| *total <= limit)
            })
            .is_ok();
        if taken {
            self.amount += more;
        }
        taken
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.budget.used[self.resource as usize].fetch_sub(self.amount, Ordering::AcqRel);
    }
}
