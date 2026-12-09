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
//! second engine and no `queueMicrotask` builtin. Web Storage is the first web-facing
//! host object family: [`WindowProxy::install_web_storage`] connects the VM's legacy
//! platform objects to the browsing-context storage service in [`storage`]. The DOM
//! is the second: [`WindowProxy::install_dom`] connects host-installed `document`
//! and node wrappers to an owned [`ae_dom::Document`]; this lane has no
//! `innerHTML`, layout, or HTML parser. Selector queries (`querySelector(All)`,
//! `getElementsByTagName`, `getElementsByClassName`, `matches`, `closest`) run the
//! `ae-css` parser and the `ae-style` matcher through the private `dom::selectors` module. `Event`/`CustomEvent`,
//! `addEventListener`, and `dispatchEvent` are implemented by the VM on top of
//! the wrappers, so listener callbacks run in the same realm and see the real
//! tree. A task's `microtasks` field is the embedder's record of jobs the task
//! queued; they are
//! appended only when the task script completes, then the checkpoint drains the live
//! queue. Jobs enqueued during the checkpoint run in that same checkpoint.
//!
//! [`WindowProxy`] is one realm. There is no cross-origin wrapper, no HTML parser,
//! and update the rendering runs only its animation-frame step:
//! [`WindowProxy::pump_animation_frames`] advances a virtual clock and invokes
//! the `requestAnimationFrame` callbacks that step 1 of the rendering update
//! would take. Rejected-promise notification and mutation-observer delivery are
//! empty because no environment is registered.
//! DOM `EventTarget` dispatch is real for script-dispatched events, but storage
//! events are still delivered as standards-shaped records: the task source has
//! no `StorageEvent` constructor or event target hook yet.

use std::cell::Ref;
use std::collections::VecDeque;

use ae_dom::Document;
use ae_gc::GcConfig;
use ae_js_vm::{EvalOutcome, Realm, VmError, WebStorageHost, WebStorageHostError, WebStorageType};
use ae_storage::StorageError;

mod dom;
mod storage;

pub use storage::{
    StorageContext, TraversableId, WEB_STORAGE_BOTTLE_QUOTA, WebStorage, WebStorageContextId,
    WebStorageError, WebStorageEvent, WebStorageRuntime,
};

/// One `WindowProxy` and its task queues.
#[derive(Debug)]
pub struct EventLoop {
    window: WindowProxy,
    queues: [VecDeque<QueuedWork>; SOURCE_COUNT],
    microtasks: VecDeque<String>,
    storage_context: Option<StorageContext>,
    performing_checkpoint: bool,
    last_exception: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueuedWork {
    Task(Task),
    Storage(WebStorageEvent),
}

/// Single-realm `WindowProxy`.
///
/// Spec: WHATWG HTML, `WindowProxy`. Cross-origin access is not implemented.
#[derive(Debug)]
pub struct WindowProxy {
    realm: Realm,
    /// The document shared with the realm's DOM host. `None` until
    /// [`WindowProxy::install_dom`] runs, and no `document` global exists then.
    dom: Option<dom::DocumentRef>,
    /// The virtual rendering clock in milliseconds since the time origin.
    ///
    /// Spec: WHATWG HTML, "Animation frames". The host owns the clock, so a
    /// frame pump is deterministic: no wall-clock reading, no sleep, and the
    /// same pump sequence produces the same timestamps.
    animation_clock_ms: f64,
}

/// Nominal interval between two rendering opportunities at 60 Hz.
///
/// Spec: WHATWG HTML, "update the rendering". The specification leaves the
/// frame rate to the user agent; this host advances the virtual clock by one
/// 60 Hz interval per [`WindowProxy::pump_animation_frames`] call.
pub const ANIMATION_FRAME_INTERVAL_MS: f64 = 1000.0 / 60.0;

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
    /// A cross-context `storage` event reached the DOM-manipulation task queue.
    ///
    /// The event remains data because this runtime tier's DOM listener model is
    /// deterministic data rather than JavaScript callbacks. Delivery through the
    /// event loop is real: mutation in another context never observes synchronous
    /// delivery and the event is consumed in task order.
    StorageEvent(WebStorageEvent),
}

/// Failure while constructing the realm.
#[derive(Debug)]
pub enum RuntimeError {
    /// The JavaScript realm could not be created.
    Realm(VmError),
    /// The embedder document could not be created or mutated.
    Dom(ae_dom::DomError),
}

impl From<ae_dom::DomError> for RuntimeError {
    fn from(error: ae_dom::DomError) -> Self {
        Self::Dom(error)
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Realm(error) => write!(formatter, "realm error: {error}"),
            Self::Dom(error) => write!(formatter, "document error: {error}"),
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
            dom: None,
            animation_clock_ms: 0.0,
        })
    }

    /// The virtual animation-frame clock, in milliseconds since the time origin.
    ///
    /// Spec: WHATWG HTML, "Animation frames". This is the value the next
    /// frame pump passes to every callback as its `DOMHighResTimeStamp`.
    #[must_use]
    pub fn animation_frame_time(&self) -> f64 {
        self.animation_clock_ms
    }

    /// Advances the virtual clock by one frame and runs the queued
    /// `requestAnimationFrame` callbacks.
    ///
    /// Spec: WHATWG HTML, "update the rendering", step 1, "run the animation
    /// frame callbacks". The clock advances whether or not a callback is
    /// queued, so a timestamp measures rendering opportunities rather than
    /// wall time; every callback of one pump receives the same timestamp and
    /// its `this` value is `undefined`. Update the rendering precedes timer
    /// tasks, so an embedder that also runs timers pumps frames first.
    ///
    /// Returns the number of callbacks invoked.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn pump_animation_frames(&mut self) -> Result<usize, RuntimeError> {
        self.animation_clock_ms += ANIMATION_FRAME_INTERVAL_MS;
        self.realm
            .run_animation_frames(self.animation_clock_ms)
            .map_err(RuntimeError::Realm)
    }

    /// Evaluates `source` in this realm.
    ///
    /// # Errors
    /// Returns the VM error for a syntax error, exception, or host failure.
    pub fn eval(&mut self, source: &str) -> Result<EvalOutcome, VmError> {
        self.realm.eval(source)
    }

    /// Installs the real `localStorage`/`sessionStorage` objects for `context`.
    ///
    /// Spec: WHATWG HTML §12.2.1–3. The realm owns the JavaScript object
    /// capabilities while `context`'s runtime service owns area selection,
    /// transactions, quota, ordering, and event broadcast.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_web_storage(&mut self, context: &StorageContext) -> Result<(), RuntimeError> {
        self.realm
            .install_web_storage(Box::new(RuntimeStorageHost {
                context: context.clone(),
            }))
            .map_err(RuntimeError::Realm)
    }

    /// Installs a real `document` bound to a fresh [`ae_dom::Document`].
    ///
    /// Spec: WHATWG HTML §7.3 (`Window.document`) and WHATWG DOM §4. The
    /// document starts with the runtime's `<html><body>` skeleton. The realm
    /// owns wrapper capability and identity; this window keeps a shared handle
    /// so embedders can inspect the tree with [`WindowProxy::document`].
    ///
    /// Selector queries are real: `querySelector(All)`, `getElementsByTagName`,
    /// `getElementsByClassName`, `matches`, and `closest` parse with `ae-css` and match
    /// with `ae-style` over this document. This lane has no `innerHTML` or layout. Events are
    /// VM-owned: a listener's `currentTarget` and the dispatch path come from
    /// the same wrappers, and the host contributes only `Node.parentNode`.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] when the document cannot be created, or
    /// [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_dom(&mut self) -> Result<(), RuntimeError> {
        let (host, document) = dom::RuntimeDomHost::new()?;
        self.realm
            .install_dom(Box::new(host))
            .map_err(RuntimeError::Realm)?;
        self.dom = Some(document);
        Ok(())
    }

    /// Replaces the installed document's children with a parse of `html`.
    ///
    /// Spec: WHATWG HTML §13.2.6 and §7.3. The input is a complete document, not a
    /// fragment: its `<!DOCTYPE>`, `<html>`, `<head>`, `<body>`, `<title>`, comments,
    /// and attributes become real nodes, and no script is executed during parsing.
    /// Embedders drive script execution themselves after the document is loaded.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Dom`] with [`ae_dom::DomError::InvalidState`] when no
    /// document is installed, or the parse/import failure for the markup.
    pub fn set_document_html(&mut self, html: &str) -> Result<(), RuntimeError> {
        let document = self
            .dom
            .as_ref()
            .ok_or(RuntimeError::Dom(ae_dom::DomError::InvalidState))?;
        document
            .try_borrow_mut()
            .map_err(|_| RuntimeError::Dom(ae_dom::DomError::InvalidState))?
            .set_document_html(html)?;
        Ok(())
    }

    /// The installed document, for embedder assertions.
    ///
    /// The borrow is held only while it is alive; JavaScript must not run
    /// during that time. Returns `None` before [`WindowProxy::install_dom`].
    #[must_use]
    pub fn document(&self) -> Option<Ref<'_, Document>> {
        self.dom.as_ref().map(dom::borrow)
    }

    /// Sets the per-eval bytecode instruction budget for this realm.
    ///
    /// [`Realm::set_instruction_fuel`]'s embedder hook. `u64::MAX` (the default)
    /// is effectively unlimited; conformance harnesses use a finite budget so a
    /// runaway test becomes a host error instead of a hung process.
    pub fn set_instruction_fuel(&mut self, fuel: u64) {
        self.realm.set_instruction_fuel(fuel);
    }
}

struct RuntimeStorageHost {
    context: StorageContext,
}

impl RuntimeStorageHost {
    fn object(&self, area: WebStorageType) -> Result<WebStorage, WebStorageHostError> {
        let result = match area {
            WebStorageType::Local => self.context.local_storage(),
            WebStorageType::Session => self.context.session_storage(),
        };
        result.map_err(storage_host_error)
    }
}

impl WebStorageHost for RuntimeStorageHost {
    fn open(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError> {
        self.object(area).map(|_| ())
    }

    fn length(&mut self, area: WebStorageType) -> Result<usize, WebStorageHostError> {
        self.object(area)?.length().map_err(storage_host_error)
    }

    fn key(
        &mut self,
        area: WebStorageType,
        index: usize,
    ) -> Result<Option<Vec<u16>>, WebStorageHostError> {
        self.object(area)?.key(index).map_err(storage_host_error)
    }

    fn keys(&mut self, area: WebStorageType) -> Result<Vec<Vec<u16>>, WebStorageHostError> {
        Ok(self
            .object(area)?
            .items()
            .map_err(storage_host_error)?
            .into_iter()
            .map(|item| item.key)
            .collect())
    }

    fn get(
        &mut self,
        area: WebStorageType,
        key: &[u16],
    ) -> Result<Option<Vec<u16>>, WebStorageHostError> {
        self.object(area)?.get(key).map_err(storage_host_error)
    }

    fn set(
        &mut self,
        area: WebStorageType,
        key: &[u16],
        value: &[u16],
    ) -> Result<(), WebStorageHostError> {
        self.object(area)?
            .set(key, value)
            .map_err(storage_host_error)?;
        Ok(())
    }

    fn remove(&mut self, area: WebStorageType, key: &[u16]) -> Result<(), WebStorageHostError> {
        self.object(area)?.remove(key).map_err(storage_host_error)?;
        Ok(())
    }

    fn clear(&mut self, area: WebStorageType) -> Result<(), WebStorageHostError> {
        self.object(area)?.clear().map_err(storage_host_error)?;
        Ok(())
    }
}

fn storage_host_error(error: WebStorageError) -> WebStorageHostError {
    match error {
        WebStorageError::Security(message) => WebStorageHostError::Security(message),
        WebStorageError::Storage(StorageError::QuotaExceeded { used, quota }) => {
            WebStorageHostError::QuotaExceeded { used, quota }
        }
        other => WebStorageHostError::Storage(other.to_string()),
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
            storage_context: None,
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
        self.queues[source_index(source)].push_back(QueuedWork::Task(task));
    }

    /// Attaches the storage context whose events this loop delivers.
    ///
    /// Spec: WHATWG HTML §12.2.1 step 4 queues storage events on the DOM
    /// manipulation task source. The event loop drains the central context queue
    /// into that task queue instead of delivering synchronously inside `setItem`.
    pub fn attach_storage_context(&mut self, context: StorageContext) {
        self.storage_context = Some(context);
    }

    /// Installs Web Storage in this loop's realm and attaches the same context's
    /// event queue, which is the normal one-window integration path.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when platform object installation fails.
    pub fn install_web_storage(&mut self, context: &StorageContext) -> Result<(), RuntimeError> {
        self.window.install_web_storage(context)?;
        self.attach_storage_context(context.clone());
        Ok(())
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

    /// Runs the update-the-rendering animation-frame step for this loop's window.
    ///
    /// Spec: WHATWG HTML, "update the rendering" step 1, "run the animation
    /// frame callbacks". The rendering update precedes the dequeue of a timer
    /// task, so a caller that owns both pumps frames before it calls
    /// [`EventLoop::run_one`]; this loop does not interleave the two itself.
    ///
    /// Returns the number of callbacks invoked.
    ///
    /// # Errors
    /// Returns [`RuntimeError::Realm`] when the interpreter cannot run.
    pub fn pump_animation_frames(&mut self) -> Result<usize, RuntimeError> {
        self.window.pump_animation_frames()
    }

    /// Runs one task, or only the checkpoint when every queue is empty.
    ///
    /// Spec: WHATWG HTML, event loop processing model, steps that dequeue a task and
    /// then perform a microtask checkpoint. Update the rendering is not run. A script
    /// exception is [`Turn::Threw`] and does not stop the loop.
    #[must_use]
    pub fn run_one(&mut self) -> Turn {
        self.last_exception = None;
        self.flush_storage_events();
        let turn = match self.pop_work() {
            Some(QueuedWork::Task(task)) => match self.window.eval(&task.script) {
                Ok(outcome) => {
                    self.microtasks.extend(task.microtasks);
                    Turn::Completed(outcome)
                }
                Err(error) => {
                    let message = error.to_string();
                    self.last_exception = Some(message.clone());
                    Turn::Threw(message)
                }
            },
            Some(QueuedWork::Storage(event)) => Turn::StorageEvent(event),
            None => Turn::Checkpoint,
        };
        self.checkpoint();
        turn
    }

    fn flush_storage_events(&mut self) {
        let Some(context) = &self.storage_context else {
            return;
        };
        match context.take_storage_events() {
            Ok(events) => {
                for event in events {
                    self.queues[source_index(TaskSource::DomManipulation)]
                        .push_back(QueuedWork::Storage(event));
                }
            }
            Err(error) => {
                self.last_exception = Some(error.to_string());
            }
        }
    }

    fn pop_work(&mut self) -> Option<QueuedWork> {
        for queue in &mut self.queues {
            if let Some(work) = queue.pop_front() {
                return Some(work);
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
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod tests {
    use ae_base::StoragePartitionId;
    use ae_storage::{StorageError, WebStorageKind, WebStorageSet};

    use super::{
        ANIMATION_FRAME_INTERVAL_MS, EventLoop, RuntimeError, Task, TaskSource, Turn,
        WebStorageError, WebStorageRuntime, WindowProxy,
    };

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn runtime() -> WebStorageRuntime {
        WebStorageRuntime::new(StoragePartitionId::new(1))
    }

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

    #[derive(Debug)]
    struct TestFailure(&'static str);

    impl std::fmt::Display for TestFailure {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(self.0)
        }
    }

    impl std::error::Error for TestFailure {}

    #[test]
    fn web_storage_area_selection_and_isolation_are_correct() -> TestResult {
        let runtime = runtime();
        let first = runtime.create_top_level_context("https://example.com/one")?;
        let second = runtime.create_top_level_context("https://example.com/two")?;
        let nested = runtime
            .create_context_in_traversable("https://example.com/frame", first.traversable()?)?;
        let other_origin = runtime.create_top_level_context("https://other.example/")?;

        first
            .local_storage()?
            .set(&units("shared"), &units("local"))?;
        first
            .session_storage()?
            .set(&units("shared"), &units("session"))?;
        assert_eq!(
            second.local_storage()?.get(&units("shared"))?,
            Some(units("local"))
        );
        assert_eq!(second.session_storage()?.get(&units("shared"))?, None);
        assert_eq!(
            nested.session_storage()?.get(&units("shared"))?,
            Some(units("session"))
        );
        assert_eq!(other_origin.local_storage()?.get(&units("shared"))?, None);
        Ok(())
    }

    #[test]
    fn web_storage_ordering_and_exact_utf16_round_trip() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("b"), &units("one"))?;
        storage.set(&units("a"), &units("two"))?;
        storage.set(&units("b"), &units("changed"))?;
        storage.remove(&units("a"))?;
        storage.set(&units("a"), &units("again"))?;
        assert_eq!(storage.key(0)?, Some(units("b")));
        assert_eq!(storage.key(1)?, Some(units("a")));
        assert_eq!(storage.get(&units("b"))?, Some(units("changed")));

        let empty: [u16; 0] = [];
        let lone_key = [0xD800_u16];
        let lone_value = [0xDC00_u16];
        let astral = units("😀");
        storage.set(&empty, &lone_value)?;
        storage.set(&lone_key, &astral)?;
        assert_eq!(storage.get(&empty)?, Some(lone_value.to_vec()));
        assert_eq!(storage.get(&lone_key)?, Some(astral));
        assert_eq!(storage.length()?, 4);
        Ok(())
    }

    #[test]
    fn web_storage_quota_failure_is_atomic_and_independent_per_bottle() -> TestResult {
        let calibration = runtime();
        let calibration_context = calibration.create_top_level_context("https://example.com/")?;
        let calibration_storage = calibration_context.local_storage()?;
        calibration_storage.set(&units("key"), &[])?;
        let empty_usage = calibration.bottle_usage(&calibration_storage)?;
        calibration_storage.set(&units("key"), &[0x20])?;
        let filled_usage = calibration.bottle_usage(&calibration_storage)?;
        assert!(filled_usage > empty_usage);
        let quota = filled_usage
            .checked_sub(1)
            .ok_or(TestFailure("calibrated storage usage underflowed"))?;

        let limited = WebStorageRuntime::with_quotas(StoragePartitionId::new(2), u64::MAX, quota);
        let context = limited.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("key"), &[])?;
        let Err(error) = storage.set(&units("key"), &[0x20]) else {
            return Err(Box::new(TestFailure(
                "oversized write unexpectedly succeeded",
            )));
        };
        assert!(matches!(
            error,
            WebStorageError::Storage(StorageError::QuotaExceeded { .. })
        ));
        assert_eq!(storage.get(&units("key"))?, Some(Vec::new()));

        let other = limited.create_top_level_context("https://x.co/")?;
        other.local_storage()?.set(&units("key"), &[])?;
        assert_eq!(other.local_storage()?.length()?, 1);
        Ok(())
    }

    #[test]
    fn session_storage_copy_is_ordered_and_then_independent() -> TestResult {
        let runtime = runtime();
        let opener = runtime.create_top_level_context("https://example.com/")?;
        let source = opener.session_storage()?;
        source.set(&units("first"), &units("1"))?;
        source.set(&units("second"), &units("2"))?;

        let auxiliary = runtime.create_auxiliary_context("https://example.com/aux", &opener)?;
        let copied = auxiliary.session_storage()?;
        assert_eq!(copied.key(0)?, Some(units("first")));
        assert_eq!(copied.key(1)?, Some(units("second")));
        assert_eq!(copied.get(&units("second"))?, Some(units("2")));

        source.set(&units("second"), &units("source-change"))?;
        copied.set(&units("first"), &units("copy-change"))?;
        assert_eq!(source.get(&units("first"))?, Some(units("1")));
        assert_eq!(copied.get(&units("second"))?, Some(units("2")));
        assert_eq!(copied.get(&units("first"))?, Some(units("copy-change")));
        Ok(())
    }

    #[test]
    fn storage_events_broadcast_only_to_other_equivalent_holders() -> TestResult {
        let runtime = runtime();
        let source_context = runtime.create_top_level_context("https://example.com/source")?;
        let target_context = runtime.create_top_level_context("https://example.com/target")?;
        let unopened_context = runtime.create_top_level_context("https://example.com/unopened")?;
        let target = target_context.local_storage()?;
        let source = source_context.local_storage()?;

        assert_eq!(
            source.set(&units("key"), &units("new"))?,
            WebStorageSet::Added
        );
        assert_eq!(source_context.pending_storage_events()?, 0);
        assert_eq!(unopened_context.pending_storage_events()?, 0);
        assert_eq!(target_context.pending_storage_events()?, 1);

        assert_eq!(
            source.set(&units("key"), &units("new"))?,
            WebStorageSet::Unchanged
        );
        source.set(&units("other"), &units("x"))?;
        source.remove(&units("key"))?;
        source.clear()?;
        source.clear()?;

        let events = target_context.take_storage_events()?;
        assert_eq!(events.len(), 4);
        let first = events.first().ok_or(TestFailure("missing set event"))?;
        assert_eq!(first.type_name, "storage");
        assert_eq!(first.key, Some(units("key")));
        assert_eq!(first.old_value, None);
        assert_eq!(first.new_value, Some(units("new")));
        assert_eq!(first.url, "https://example.com/source");
        let first_area = first
            .storage_area
            .as_ref()
            .ok_or(TestFailure("missing storageArea"))?;
        assert_eq!(first_area, &target);
        assert_eq!(first_area.context(), target_context.id());
        assert_eq!(first_area.kind(), WebStorageKind::Local);
        assert!(!first.event.bubbles);
        assert!(!first.event.cancelable);

        assert_eq!(
            events.get(1).map(|event| event.key.clone()),
            Some(Some(units("other")))
        );
        let removal = events.get(2).ok_or(TestFailure("missing remove event"))?;
        assert_eq!(removal.key, Some(units("key")));
        assert_eq!(removal.old_value, Some(units("new")));
        assert_eq!(removal.new_value, None);
        let clear = events.get(3).ok_or(TestFailure("missing clear event"))?;
        assert_eq!(clear.key, None);
        assert_eq!(clear.old_value, None);
        assert_eq!(clear.new_value, None);
        assert_eq!(target_context.pending_storage_events()?, 0);
        Ok(())
    }

    #[test]
    fn session_storage_events_do_not_cross_traversables() -> TestResult {
        let runtime = runtime();
        let first = runtime.create_top_level_context("https://example.com/")?;
        let nested = runtime
            .create_context_in_traversable("https://example.com/frame", first.traversable()?)?;
        let other_tab = runtime.create_top_level_context("https://example.com/")?;
        let _nested_holder = nested.session_storage()?;
        let _other_tab_holder = other_tab.session_storage()?;

        first
            .session_storage()?
            .set(&units("session-key"), &units("value"))?;
        assert_eq!(nested.pending_storage_events()?, 1);
        assert_eq!(other_tab.pending_storage_events()?, 0);
        Ok(())
    }

    #[test]
    fn opaque_origins_and_disabled_storage_throw_security_errors() -> TestResult {
        let runtime = runtime();
        let opaque = runtime.create_top_level_context("mailto:user@example.com")?;
        assert!(matches!(
            opaque.local_storage(),
            Err(WebStorageError::Security(_))
        ));

        let context = runtime.create_top_level_context("https://example.com/")?;
        let storage = context.local_storage()?;
        storage.set(&units("key"), &units("value"))?;
        runtime.set_storage_enabled(false)?;
        assert!(matches!(
            storage.length(),
            Err(WebStorageError::Security(_))
        ));
        runtime.set_storage_enabled(true)?;
        assert_eq!(storage.get(&units("key"))?, Some(units("value")));
        Ok(())
    }

    #[test]
    fn storage_events_are_delivered_as_dom_manipulation_turns() -> TestResult {
        let runtime = runtime();
        let source_context = runtime.create_top_level_context("https://example.com/source")?;
        let target_context = runtime.create_top_level_context("https://example.com/target")?;
        let mut target_loop = EventLoop::new()?;
        target_loop.install_web_storage(&target_context)?;
        target_loop.window().eval("localStorage")?;
        assert!(matches!(target_loop.run_one(), Turn::Checkpoint));

        source_context
            .local_storage()?
            .set(&units("event-key"), &units("event-value"))?;
        let turn = target_loop.run_one();
        let Turn::StorageEvent(event) = turn else {
            return Err(Box::new(TestFailure("storage event did not run as a task")));
        };
        assert_eq!(event.key, Some(units("event-key")));
        assert_eq!(event.new_value, Some(units("event-value")));
        assert!(matches!(target_loop.run_one(), Turn::Checkpoint));
        Ok(())
    }

    #[test]
    fn javascript_storage_objects_methods_properties_and_unicode_are_real() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("https://example.com/")?;
        let mut event_loop = EventLoop::new()?;
        event_loop.install_web_storage(&context)?;
        let window = event_loop.window();

        for source in [
            "typeof localStorage === 'object'",
            "typeof sessionStorage === 'object'",
            "localStorage === localStorage",
            "sessionStorage === sessionStorage",
            "localStorage !== sessionStorage",
            "Object.getPrototypeOf(localStorage) === Storage.prototype",
            "typeof localStorage.getItem === 'function'",
        ] {
            assert_eq!(window.eval(source)?.value, "true", "{source}");
        }
        window.eval("localStorage.setItem('first', '1')")?;
        assert_eq!(window.eval("localStorage.getItem('first')")?.value, "1");
        assert_eq!(window.eval("localStorage.first")?.value, "1");
        window.eval("localStorage.second = 'two'")?;
        assert_eq!(window.eval("localStorage['second']")?.value, "two");
        assert_eq!(window.eval("localStorage.length")?.value, "2");
        assert_eq!(window.eval("localStorage.key(0)")?.value, "first");
        assert_eq!(window.eval("localStorage.key(1)")?.value, "second");
        assert_eq!(window.eval("localStorage.key(2) === null")?.value, "true");
        window.eval("localStorage['😀'] = 'astral'")?;
        assert_eq!(window.eval("localStorage.getItem('😀')")?.value, "astral");
        assert_eq!(
            window.eval("localStorage.missing === undefined")?.value,
            "true"
        );
        assert_eq!(
            window
                .eval("localStorage.getItem('missing') === null")?
                .value,
            "true"
        );
        assert_eq!(
            window.eval("Object.keys(localStorage).join('|')")?.value,
            "first|second|😀"
        );

        window.eval("localStorage.setItem('getItem', 'hidden')")?;
        assert_eq!(
            window.eval("typeof localStorage.getItem")?.value,
            "function"
        );
        assert_eq!(
            window.eval("localStorage.getItem('getItem')")?.value,
            "hidden"
        );
        assert!(
            !window
                .eval("Object.keys(localStorage).join('|')")?
                .value
                .contains("getItem")
        );

        window.eval("delete localStorage.second")?;
        assert_eq!(
            window
                .eval("localStorage.getItem('second') === null")?
                .value,
            "true"
        );
        window.eval("Object.defineProperty(localStorage, 'defined', { value: 42 })")?;
        assert_eq!(window.eval("localStorage.getItem('defined')")?.value, "42");
        window.eval("localStorage.clear()")?;
        assert_eq!(window.eval("localStorage.length")?.value, "0");
        Ok(())
    }

    #[test]
    fn javascript_storage_getter_throws_security_for_opaque_origin() -> TestResult {
        let runtime = runtime();
        let context = runtime.create_top_level_context("mailto:user@example.com")?;
        let mut event_loop = EventLoop::new()?;
        event_loop.install_web_storage(&context)?;
        let result = event_loop.window().eval("localStorage");
        assert!(matches!(
            result,
            Err(ae_js_vm::VmError::Exception { ref name, .. }) if name == "SecurityError"
        ));
        Ok(())
    }

    /// Spec: WHATWG HTML, "Animation frames". `requestAnimationFrame` is a
    /// `Window` member, so it exists before any document is installed, and the
    /// timestamp is the host's virtual clock rather than wall time.
    #[test]
    fn animation_frames_run_on_the_host_virtual_clock() -> TestResult {
        let mut window = WindowProxy::new()?;
        assert_eq!(
            window.eval("typeof requestAnimationFrame")?.value,
            "function"
        );
        assert_eq!(
            window.eval("typeof cancelAnimationFrame")?.value,
            "function"
        );
        window.eval(
            "var stamp = -1;
             requestAnimationFrame(function (now) { stamp = now; });",
        )?;
        assert_eq!(window.animation_frame_time(), 0.0);
        assert_eq!(window.pump_animation_frames()?, 1);
        assert_eq!(window.animation_frame_time(), ANIMATION_FRAME_INTERVAL_MS);
        assert_eq!(
            window.eval("stamp")?.value,
            ANIMATION_FRAME_INTERVAL_MS.to_string()
        );
        // The queue drained; the clock still advances by exactly one frame.
        assert_eq!(window.pump_animation_frames()?, 0);
        assert_eq!(
            window.animation_frame_time(),
            2.0 * ANIMATION_FRAME_INTERVAL_MS
        );
        Ok(())
    }

    /// Spec: WHATWG HTML, "Animation frames". `cancelAnimationFrame` marks the
    /// queued callback, so it never runs, and a later frame is unaffected.
    #[test]
    fn cancelled_animation_frames_never_run() -> TestResult {
        let mut window = WindowProxy::new()?;
        window.eval(
            "var ran = 0;
             var first = requestAnimationFrame(function () { ran += 1; });
             cancelAnimationFrame(first);
             requestAnimationFrame(function () { ran += 10; });",
        )?;
        assert_eq!(window.pump_animation_frames()?, 1);
        assert_eq!(window.eval("ran")?.value, "10");
        Ok(())
    }

    /// Spec: WHATWG HTML, "update the rendering" step 1. Update the rendering
    /// precedes the dequeue of a timer task, so the frame pump is what makes a
    /// callback visible to the next timer task.
    #[test]
    fn animation_frames_pump_before_the_next_timer_task() -> TestResult {
        let mut event_loop = EventLoop::new()?;
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "var order = [];
                         requestAnimationFrame(function () { order.push('frame'); });"
                    .to_owned(),
                microtasks: Vec::new(),
            },
        );
        assert!(matches!(event_loop.run_one(), Turn::Completed(_)));
        event_loop.queue_task(
            TaskSource::Timer,
            Task {
                script: "order.push('timer'); order.join(',')".to_owned(),
                microtasks: Vec::new(),
            },
        );
        assert_eq!(event_loop.pump_animation_frames()?, 1);
        let turn = event_loop.run_one();
        assert!(
            matches!(turn, Turn::Completed(ref outcome) if outcome.value == "frame,timer"),
            "timer task must observe the frame callback first: {turn:?}"
        );
        Ok(())
    }
}
