//! Open-task counter. Quiet means nothing is in flight. There is no timer.

use std::fmt;

/// Count of tasks an agent action is waiting on.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Quiescence {
    open: u64,
}

/// A begin or end that would wrap the counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuiescenceError {
    /// [`Quiescence::end_task`] ran with no open task.
    UnbalancedEnd,
    /// [`Quiescence::begin_task`] would overflow `u64`.
    TooManyTasks,
}

impl fmt::Display for QuiescenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnbalancedEnd => formatter.write_str("end_task with no open task"),
            Self::TooManyTasks => formatter.write_str("too many open tasks"),
        }
    }
}

impl std::error::Error for QuiescenceError {}

impl Quiescence {
    /// No open tasks.
    #[must_use]
    pub const fn new() -> Self {
        Self { open: 0 }
    }

    /// Records one open task.
    ///
    /// # Errors
    /// Returns [`QuiescenceError::TooManyTasks`] instead of wrapping.
    pub const fn begin_task(&mut self) -> Result<(), QuiescenceError> {
        match self.open.checked_add(1) {
            Some(open) => {
                self.open = open;
                Ok(())
            }
            None => Err(QuiescenceError::TooManyTasks),
        }
    }

    /// Records one finished task.
    ///
    /// # Errors
    /// Returns [`QuiescenceError::UnbalancedEnd`] when nothing is open. The
    /// counter stays put; it does not wrap.
    pub const fn end_task(&mut self) -> Result<(), QuiescenceError> {
        match self.open.checked_sub(1) {
            Some(open) => {
                self.open = open;
                Ok(())
            }
            None => Err(QuiescenceError::UnbalancedEnd),
        }
    }

    /// `true` when no task opened by [`Self::begin_task`] is still open.
    #[must_use]
    pub const fn is_quiet(&self) -> bool {
        self.open == 0
    }

    /// Number of currently open tasks.
    #[must_use]
    pub const fn open_tasks(&self) -> u64 {
        self.open
    }
}

#[cfg(test)]
mod tests {
    use super::{Quiescence, QuiescenceError};

    #[test]
    fn quiet_means_zero_open_tasks_and_extra_ends_do_not_wrap() -> Result<(), QuiescenceError> {
        let mut tasks = Quiescence::new();
        assert!(tasks.is_quiet());
        assert_eq!(tasks.end_task(), Err(QuiescenceError::UnbalancedEnd));
        assert!(tasks.is_quiet());

        tasks.begin_task()?;
        assert!(!tasks.is_quiet());
        tasks.begin_task()?;
        assert!(!tasks.is_quiet());
        tasks.end_task()?;
        assert!(!tasks.is_quiet());
        tasks.end_task()?;
        assert!(tasks.is_quiet());

        assert_eq!(tasks.end_task(), Err(QuiescenceError::UnbalancedEnd));
        assert_eq!(tasks.end_task(), Err(QuiescenceError::UnbalancedEnd));
        assert!(tasks.is_quiet());
        tasks.begin_task()?;
        tasks.end_task()?;
        assert!(tasks.is_quiet());
        Ok(())
    }
}
