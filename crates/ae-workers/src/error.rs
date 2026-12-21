//! Worker mailbox failures.

use std::fmt;

/// Failure of a worker mailbox or worklet clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerError {
    /// The dedicated channel no longer accepts posts.
    Closed,
    /// The service worker has not been activated.
    NotActivated,
    /// The service worker was unregistered and is now redundant.
    Redundant,
    /// The worker lifecycle transition is not valid from its current state.
    WrongState,
    /// Structured clone rejected the value or transfer list.
    DataClone,
    /// The client id is not connected.
    UnknownClient,
    /// The scope was empty or contained a NUL.
    InvalidScope,
    /// The method, URL, or client URL was empty or contained a NUL.
    InvalidRequest,
    /// The recorded status was outside 100..=599.
    InvalidStatus,
    /// The target rate was outside 1..=240.
    InvalidRate,
    /// A frame index or client id overflowed.
    Overflow,
    /// Deadline arithmetic could not name the due frame.
    Schedule,
}

impl fmt::Display for WorkerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Closed => "worker channel is closed",
            Self::NotActivated => "service worker is not activated",
            Self::Redundant => "service worker is redundant",
            Self::WrongState => "service worker lifecycle transition is not allowed",
            Self::DataClone => "structured clone rejected the message",
            Self::UnknownClient => "worker client was not found",
            Self::InvalidScope => "service worker scope is empty or contains NUL",
            Self::InvalidRequest => "worker request is empty or contains NUL",
            Self::InvalidStatus => "recorded response status must be 100..=599",
            Self::InvalidRate => "worklet rate must be 1..=240 Hz",
            Self::Overflow => "worker counter overflowed",
            Self::Schedule => "worklet deadline arithmetic missed the due frame",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for WorkerError {}
