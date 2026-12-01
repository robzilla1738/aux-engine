#![forbid(unsafe_code)]

//! HTML event loop for one `Window`.
//!
//! Spec: WHATWG HTML, event loop processing model and perform a microtask checkpoint.
//! Choosing which task queue to run is implementation-defined. This loop runs the
//! oldest task from the highest-priority source: user interaction, DOM manipulation,
//! networking, history traversal, timers, then idle.
//!
//! A task is a JavaScript source string. Microtasks are source strings too. Both run
//! through [`ae_js_vm::Realm::eval`]. This is the VM's embedder API. There is no
//! second engine, no `queueMicrotask` builtin, and no host objects. A task's
//! `microtasks` field is the embedder's record of jobs the task queued; they are
//! appended only when the task script completes, then the checkpoint drains the live
//! queue. Jobs enqueued during the checkpoint run in that same checkpoint.
//!
//! [`WindowProxy`] is one realm. There is no cross-origin wrapper, no document
//! environment, and no "update the rendering" step. Rejected-promise notification and
//! mutation-observer delivery are empty because no environment is registered.

use std::collections::VecDeque;

use ae_gc::GcConfig;
use ae_js_vm::{EvalOutcome, Realm, VmError};

/// One `WindowProxy` and its task queues.
#[derive(Debug)]
pub struct EventLoop {
    window: WindowProxy,
    queues: [VecDeque<Task>; SOURCE_COUNT],
    microtasks: VecDeque<String>,
    performing_checkpoint: bool,
    last_exception: Option<String>,
}

/// Single-realm `WindowProxy`.
///
/// Spec: WHATWG HTML, `WindowProxy`. Cross-origin access is not implemented.
#[derive(Debug)]
pub struct WindowProxy {
    realm: Realm,
}

/// Task source used to pick a queue.
///
/// Spec: WHATWG HTML, task source. The priority among sources is this engine's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSource {
    /// Input and user-agent interaction.
    UserInteraction,
    /// DOM mutation tasks.
    DomManipulation,
    /// Fetch and network completion.
    Networking,
    /// Session history traversal.
    HistoryTraversal,
    /// Timers.
    Timer,
    /// Idle work.
    Idle,
}

/// One task. `microtasks` are queued only if `script` evaluates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Script source evaluated as the task.
    pub script: String,
    /// Microtask sources associated with this task.
    pub microtasks: Vec<String>,
}

/// One turn of the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// No task was queued. The microtask checkpoint still ran.
    Checkpoint,
    /// The task script completed. Its value is the script's completion.
    Completed(EvalOutcome),
    /// The task script failed. Its microtasks were not queued.
    Threw(String),
}

/// Failure while constructing the realm.
#[derive(Debug)]
pub enum RuntimeError {
    /// The JavaScript realm could not be created.
    Realm(VmError),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Realm(error) => write!(formatter, "realm error: {error}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

const SOURCE_COUNT: usize = 6;

impl WindowProxy {
    /// Proxy around a realm in the small embedder cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn new() -> Result<Self, RuntimeError> {
        Self::with_config(embedder_cage())
    }

    /// Proxy around a realm with `config`. [`GcConfig::default`] is the production cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn with_config(config: GcConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            realm: Realm::with_config(config).map_err(RuntimeError::Realm)?,
        })
    }

    /// Evaluates `source` in this realm.
    ///
    /// # Errors
    /// Returns the VM error for a syntax error, exception, or host failure.
    pub fn eval(&mut self, source: &str) -> Result<EvalOutcome, VmError> {
        self.realm.eval(source)
    }
}

impl EventLoop {
    /// Loop whose window uses the small embedder cage.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn new() -> Result<Self, RuntimeError> {
        Self::with_config(embedder_cage())
    }

    /// Loop whose window uses `config`.
    ///
    /// # Errors
    /// Returns [`RuntimeError`] when the realm cannot be constructed.
    pub fn with_config(config: GcConfig) -> Result<Self, RuntimeError> {
        Ok(Self {
            window: WindowProxy::with_config(config)?,
            queues: std::array::from_fn(|_| VecDeque::new()),
            microtasks: VecDeque::new(),
            performing_checkpoint: false,
            last_exception: None,
        })
    }

    /// The window's realm wrapper.
    #[must_use]
    pub const fn window(&mut self) -> &mut WindowProxy {
        &mut self.window
    }

    /// Queues `task` on `source`.
    pub fn queue_task(&mut self, source: TaskSource, task: Task) {
        self.queues[source_index(source)].push_back(task);
    }

    /// Queues a microtask source. It runs at the next checkpoint.
    pub fn queue_microtask(&mut self, script: impl Into<String>) {
        self.microtasks.push_back(script.into());
    }

    /// Most recent task or microtask exception from the last [`Self::run_one`].
    #[must_use]
    pub fn last_exception(&self) -> Option<&str> {
        self.last_exception.as_deref()
    }

    /// Runs one task, or only the checkpoint when every queue is empty.
    ///
    /// Spec: WHATWG HTML, event loop processing model, steps that dequeue a task and
    /// then perform a microtask checkpoint. Update the rendering is not run. A script
    /// exception is [`Turn::Threw`] and does not stop the loop.
    #[must_use]
    pub fn run_one(&mut self) -> Turn {
        self.last_exception = None;
        let turn = if let Some(task) = self.pop_task() {
            match self.window.eval(&task.script) {
                Ok(outcome) => {
                    self.microtasks.extend(task.microtasks);
                    Turn::Completed(outcome)
                }
                Err(error) => {
                    let message = error.to_string();
                    self.last_exception = Some(message.clone());
                    Turn::Threw(message)
                }
            }
        } else {
            Turn::Checkpoint
        };
        self.checkpoint();
        turn
    }

    fn pop_task(&mut self) -> Option<Task> {
        for queue in &mut self.queues {
            if let Some(task) = queue.pop_front() {
                return Some(task);
            }
        }
        None
    }

    /// Spec: WHATWG HTML, perform a microtask checkpoint.
    ///
    /// Re-entry returns immediately. The queue is not snapshotted, so a microtask
    /// queued before the next pop runs in this checkpoint. Rejected promises and
    /// mutation observers have no registered environment, so those steps are empty.
    fn checkpoint(&mut self) {
        if self.performing_checkpoint {
            return;
        }
        self.performing_checkpoint = true;
        while let Some(script) = self.microtasks.pop_front() {
            if let Err(error) = self.window.eval(&script) {
                self.last_exception = Some(error.to_string());
            }
        }
        self.performing_checkpoint = false;
    }
}

const fn source_index(source: TaskSource) -> usize {
    match source {
        TaskSource::UserInteraction => 0,
        TaskSource::DomManipulation => 1,
        TaskSource::Networking => 2,
        TaskSource::HistoryTraversal => 3,
        TaskSource::Timer => 4,
        TaskSource::Idle => 5,
    }
}

fn embedder_cage() -> GcConfig {
    GcConfig {
        reserved_bytes: 16 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use super::{EventLoop, RuntimeError, Task, TaskSource, Turn};

    #[test]
    fn microtasks_run_before_the_next_task() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "var x = 1; x".to_owned(),
                microtasks: vec!["x = x + 1".to_owned()],
            },
        );
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "x".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let first = event_loop.run_one();
        assert!(matches!(first, Turn::Completed(ref outcome) if outcome.value == "1"));
        let second = event_loop.run_one();
        assert!(matches!(second, Turn::Completed(ref outcome) if outcome.value == "2"));
        Ok(())
    }

    #[test]
    fn queued_microtask_runs_before_a_later_task() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_microtask("var z = 1");
        let checkpoint = event_loop.run_one();
        assert!(matches!(checkpoint, Turn::Checkpoint));
        event_loop.queue_task(
            TaskSource::DomManipulation,
            Task {
                script: "z".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let turn = event_loop.run_one();
        assert!(matches!(turn, Turn::Completed(ref outcome) if outcome.value == "1"));
        Ok(())
    }

    #[test]
    fn user_interaction_runs_before_idle() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Idle,
            Task {
                script: "'idle'".to_owned(),
                microtasks: Vec::new(),
            },
        );
        event_loop.queue_task(
            TaskSource::UserInteraction,
            Task {
                script: "'ui'".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let first = event_loop.run_one();
        assert!(matches!(first, Turn::Completed(ref outcome) if outcome.value == "ui"));
        let second = event_loop.run_one();
        assert!(matches!(second, Turn::Completed(ref outcome) if outcome.value == "idle"));
        Ok(())
    }

    #[test]
    fn thrown_task_does_not_queue_its_microtasks() -> Result<(), RuntimeError> {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Networking,
            Task {
                script: "var bad = 0; throw 1".to_owned(),
                microtasks: vec!["bad = 2".to_owned()],
            },
        );
        event_loop.queue_task(
            TaskSource::Networking,
            Task {
                script: "bad".to_owned(),
                microtasks: Vec::new(),
            },
        );
        let failed = event_loop.run_one();
        assert!(matches!(failed, Turn::Threw(_)));
        let next = event_loop.run_one();
        assert!(matches!(next, Turn::Completed(ref outcome) if outcome.value == "0"));
        Ok(())
    }
}
