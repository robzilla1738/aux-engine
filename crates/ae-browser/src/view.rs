//! One view: its history, its renderer, and the page that runs in it.
//!
//! Every view has a thread of its own. It never waits for the page or for the
//! delegate: requests go to the renderer and are matched with their answers when
//! they come back, so a page that hangs holds up nobody, and Stop always gets
//! through.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ae_base::StoragePartitionId;
use ae_ipc_schema::{
    ActivationResult, ActivationTarget, DocumentState, DomOp, DomResult, ImeKind, KeyKind,
    PendingNavigation, PointerKind, TextSource,
};
use ae_kernel::{
    BrowserKernel, Extent, InputOutcome, IsolatedSession, IsolationMode, NavigationOutcome,
    Outcome, RequestId, Trace,
};
use ae_net::document_policy::DocumentPolicy;
use ae_net::service::NetworkService;
use ae_url::Url;

use crate::callbacks::{Callbacks, Notice, Verdict};
use crate::contract::{
    ActionResult, AgentAction, ContextMenuRequest, CrashInfo, DeliveredFrame, EmbedError,
    ExtractedPage, FocusedElement, FrameAtomicSnapshot, FrameDamage, FramePayload, FrameSink,
    HistoryState, InputReply, JsValue, LoadEvent, NavigationId, NavigationRequest,
    NewWindowRequest, PageState, PointerPhase, ReadOptions, ResultSender, ScriptWorld,
    SemanticTree, SemanticTreeNode, SnapshotOptions, TreeOptions, ViewInput,
};
use crate::network::{AddressSpaces, FetchedDocument, fetch_document};
use crate::{Telemetry, endpoint};

/// How soon the view looks for an answer that is due.
const ANSWER_POLL: Duration = Duration::from_millis(1);
/// How soon it notices that an idle renderer died.
const EXIT_POLL: Duration = Duration::from_millis(250);
/// One animation frame at 60 Hz.
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Slowest pace of a hidden page's timers.
/// Spec: WHATWG HTML §8.7 allows this much delay; browsers use one second.
const HIDDEN_INTERVAL: Duration = Duration::from_secs(1);
/// Longest load, subresources included, that the renderer may take.
const LOAD_DEADLINE: Duration = Duration::from_secs(120);
/// Age of an unanswered request that makes a page unresponsive.
const HANG_THRESHOLD: Duration = Duration::from_secs(2);
/// How long a page has to stay unchanged, with nothing in flight, to be idle.
const QUIET_PERIOD: Duration = Duration::from_millis(500);
/// Longest an agent waits for a page that keeps changing.
const IDLE_LIMIT: Duration = Duration::from_secs(30);

/// What the rest of the browser asks of a view.
pub(crate) enum ViewCommand {
    Navigate {
        id: NavigationId,
        req: NavigationRequest,
        tx: Option<ResultSender<NavigationId>>,
    },
    Traverse {
        id: NavigationId,
        delta: i32,
        tx: ResultSender<NavigationId>,
    },
    Stop,
    /// The delegate answered whether a navigation may go ahead.
    Decided {
        id: NavigationId,
        verdict: Verdict,
    },
    /// A loader thread finished.
    Fetched {
        id: NavigationId,
        result: Result<FetchedDocument, EmbedError>,
    },
    Input {
        input: ViewInput,
        tx: ResultSender<InputReply>,
    },
    SetVisible(bool),
    Resize(Extent),
    Evaluate {
        world: ScriptWorld,
        source: String,
        tx: ResultSender<JsValue>,
    },
    SemanticTree {
        opts: TreeOptions,
        tx: ResultSender<SemanticTree>,
    },
    ReadPage {
        opts: ReadOptions,
        tx: ResultSender<ExtractedPage>,
    },
    Perform {
        action: AgentAction,
        tx: ResultSender<ActionResult>,
    },
    AtomicSnapshot {
        opts: SnapshotOptions,
        tx: ResultSender<FrameAtomicSnapshot>,
    },
    Close(Option<Sender<()>>),
}

/// What a view needs from the browser around it.
#[derive(Clone)]
pub(crate) struct ViewHost {
    pub(crate) kernel: Arc<Mutex<BrowserKernel>>,
    pub(crate) network: Arc<NetworkService>,
    pub(crate) storage_partition: StoragePartitionId,
    pub(crate) telemetry: Arc<Telemetry>,
    pub(crate) address_spaces: Arc<AddressSpaces>,
    pub(crate) next_navigation: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) system_fonts: bool,
}

/// One entry of the session history.
///
/// Spec: WHATWG HTML §7.4.1.1 (session history entries).
struct HistoryEntry {
    request: NavigationRequest,
    url: String,
    scroll: (i32, i32),
}

/// What a navigation does to the history once it commits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryStep {
    Push,
    Replace,
    To(usize),
}

/// Who is told how a navigation ended.
enum Reply {
    Nobody,
    Navigation(ResultSender<NavigationId>),
}

impl Reply {
    fn settle(self, outcome: Result<NavigationId, EmbedError>) {
        match self {
            Self::Nobody => {}
            Self::Navigation(tx) => tx.send(outcome),
        }
    }
}

/// A navigation that has been asked for and not finished.
struct Navigation {
    id: NavigationId,
    request: NavigationRequest,
    step: HistoryStep,
    cancel: Arc<AtomicBool>,
    reply: Reply,
    /// Set once the renderer has the document.
    rendering: Option<Rendering>,
}

/// The document a renderer is loading.
struct Rendering {
    url: String,
    /// Policy header values it was served with.
    policy: String,
}

/// Who waits for a renderer's answer.
enum Waiter {
    Load(NavigationId),
    /// Nobody; the answer only has to be taken.
    Settled,
    /// The focusable elements, to move focus with.
    FocusStops {
        backwards: bool,
    },
    /// The frame a scroll or resize answers with.
    Frame,
    Tick,
    State,
    /// The focused element's current value, read after its state arrives.
    FocusedValue,
    PendingNavigation,
    Location,
    Input(InputWaiter),
    /// The element under a click, which may be a link or a control.
    ClickTarget(InputWaiter, InputReply),
    /// What activating an element led to.
    Activation(InputWaiter, InputReply),
    Evaluate(ResultSender<JsValue>),
    SemanticTree(TreeOptions, ResultSender<SemanticTree>),
    ReadPage(ResultSender<ExtractedPage>),
    Snapshot(SnapshotOptions, ResultSender<FrameAtomicSnapshot>),
    ActionFrame(ResultSender<ActionResult>, String),
    /// The element a context-menu request was made on.
    ContextMenu {
        x: i32,
        y: i32,
    },
    /// A history traversal waiting to hear the child's current stack position.
    HistoryProbe {
        id: NavigationId,
        delta: i32,
        tx: ResultSender<NavigationId>,
    },
    /// A same-document history traversal running in the child.
    HistoryStep {
        id: NavigationId,
        tx: ResultSender<NavigationId>,
    },
}

/// An input event on its way through the page.
struct InputWaiter {
    /// The event can activate what it hits.
    activates: Option<ActivateBy>,
    /// A secondary-button press whose hit element is reported as a context
    /// menu request once the page lets the event through.
    context_menu: Option<(f32, f32)>,
    reply: InputTx,
}

#[derive(Clone, Copy)]
enum ActivateBy {
    Click(f32, f32),
    Focus(u64),
    FormOfFocus,
    NextStop { backwards: bool },
    Scroll { dx: f32, dy: f32 },
}

enum InputTx {
    Nobody,
    Host(ResultSender<InputReply>),
    Agent(ResultSender<ActionResult>, String),
}

pub(crate) struct View {
    id: u64,
    host: ViewHost,
    callbacks: Callbacks,
    sink: Arc<dyn FrameSink>,
    commands: Sender<ViewCommand>,
    extent: Extent,
    /// Geometry the page was last told about.
    told: Extent,
    visible: bool,
    session: Option<IsolatedSession>,
    site: Option<String>,
    /// The endpoint of the document the renderer was last given. Another one
    /// taking its place, or the renderer going, ends it.
    loader: Option<endpoint::Revoker>,
    trace: Trace,
    /// URL the renderer's document was loaded from.
    committed_url: String,
    /// The committed document's policy.
    policy: Option<Arc<DocumentPolicy>>,
    page: PageState,
    document: DocumentState,
    history: Vec<HistoryEntry>,
    position: usize,
    /// A navigation the delegate has not answered about yet.
    proposal: Option<Navigation>,
    navigation: Option<Navigation>,
    waiting: HashMap<RequestId, Waiter>,
    /// Agents waiting for the view to settle, and since when.
    idle: Vec<(Instant, ResultSender<ActionResult>)>,
    /// When the page last changed.
    last_change: Instant,
    /// Zero of the document's clock.
    epoch: Instant,
    next_tick: Option<Instant>,
    ticking: bool,
    responsive: bool,
    next_exit_check: Instant,
    last_frame: Option<DeliveredFrame>,
    sequence: u64,
}

fn failed(message: impl Into<String>) -> EmbedError {
    EmbedError::Response(message.into())
}

/// System fonts as one bundle every renderer maps read-only.
fn system_font_bundle() -> &'static [u8] {
    static BUNDLE: OnceLock<Vec<u8>> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        ae_text::discover_system_fonts()
            .map(|fonts| ae_text::pack_font_bundle(&fonts))
            .unwrap_or_default()
    })
}

/// Site a document's process is locked to.
fn site_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|url| url.as_site_key().map(|site| site.to_string()))
        .unwrap_or_else(|| url.to_owned())
}

/// Whether going from `from` to `to` only changes the fragment.
///
/// Spec: WHATWG HTML §7.4.2.2 (navigate, fragment step).
fn is_fragment_navigation(from: &str, to: &str) -> bool {
    let (Ok(from), Ok(to)) = (Url::parse(from), Url::parse(to)) else {
        return false;
    };
    to.fragment().is_some() && from.serialize(true) == to.serialize(true)
}

impl View {
    pub(crate) fn new(
        id: u64,
        host: ViewHost,
        extent: Extent,
        callbacks: Callbacks,
        sink: Arc<dyn FrameSink>,
        commands: Sender<ViewCommand>,
    ) -> Self {
        let now = Instant::now();
        Self {
            id,
            host,
            callbacks,
            sink,
            commands,
            extent,
            told: extent,
            visible: true,
            session: None,
            site: None,
            loader: None,
            trace: Trace::sink(),
            committed_url: String::new(),
            policy: None,
            page: PageState::default(),
            document: empty_document_state(),
            history: Vec::new(),
            position: 0,
            proposal: None,
            navigation: None,
            waiting: HashMap::new(),
            idle: Vec::new(),
            last_change: now,
            epoch: now,
            next_tick: None,
            ticking: false,
            responsive: true,
            next_exit_check: now,
            last_frame: None,
            sequence: 0,
        }
    }

    /// Runs the view until it is closed.
    pub(crate) fn run(mut self, commands: &Receiver<ViewCommand>) {
        loop {
            match commands.recv_timeout(self.next_wait()) {
                Ok(ViewCommand::Close(done)) => {
                    self.close();
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    return;
                }
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.close();
                    return;
                }
            }
            self.collect_answers();
            self.check_renderer();
            self.send_resize();
            self.tick();
            self.report_idle();
        }
    }

    fn next_wait(&self) -> Duration {
        if !self.waiting.is_empty() {
            return ANSWER_POLL;
        }
        if !self.idle.is_empty() {
            return QUIET_PERIOD
                .saturating_sub(self.last_change.elapsed())
                .max(ANSWER_POLL);
        }
        if self.session.is_none() {
            return Duration::from_secs(3600);
        }
        let exit = self
            .next_exit_check
            .saturating_duration_since(Instant::now());
        match self.next_tick {
            Some(tick) => exit.min(tick.saturating_duration_since(Instant::now())),
            None => exit,
        }
    }

    fn close(&mut self) {
        self.proposal = None;
        if let Some(navigation) = self.navigation.take() {
            navigation.cancel.store(true, Ordering::Release);
        }
        self.waiting.clear();
        self.end_session();
        self.host.telemetry.set_renderer(self.id, None);
    }

    /// Lets go of the renderer. Its script is interrupted first, so that a page
    /// that loops does not hold up its own goodbye.
    fn end_session(&mut self) {
        self.loader = None;
        if let Some(mut session) = self.session.take() {
            session.stop_frame(session.root_frame(), &mut self.trace);
            let _ = session.shutdown();
        }
    }

    fn handle(&mut self, command: ViewCommand) {
        match command {
            ViewCommand::Navigate { id, req, tx } => {
                let reply = tx.map_or(Reply::Nobody, Reply::Navigation);
                let step = if req.replace {
                    HistoryStep::Replace
                } else {
                    HistoryStep::Push
                };
                self.propose(id, req, step, reply);
            }
            ViewCommand::Decided { id, verdict } => self.decided(id, verdict),
            ViewCommand::Traverse { id, delta, tx } => self.traverse(id, delta, tx),
            ViewCommand::Stop => self.stop(),
            ViewCommand::Fetched { id, result } => self.fetched(id, result),
            ViewCommand::Input { input, tx } => self.input(input, InputTx::Host(tx)),
            ViewCommand::SetVisible(visible) => {
                let shown = !self.visible && visible;
                self.visible = visible;
                if shown {
                    self.deliver_last_frame();
                }
                self.schedule_tick();
            }
            ViewCommand::Resize(extent) => {
                self.extent = extent;
            }
            ViewCommand::Evaluate { world, source, tx } => self.evaluate(&world, &source, tx),
            ViewCommand::SemanticTree { opts, tx } => {
                self.ask_tree(tx, |tx| Waiter::SemanticTree(opts, tx));
            }
            ViewCommand::AtomicSnapshot { opts, tx } => {
                self.ask_tree(tx, |tx| Waiter::Snapshot(opts, tx));
            }
            ViewCommand::ReadPage { opts, tx } => {
                if !opts.exclude_hidden_provenance {
                    tx.send(Err(failed(
                        "read_page without excluding hidden text is not implemented yet (AGENT-01)",
                    )));
                    return;
                }
                self.ask(
                    |session, trace| {
                        session.submit_visible_text(session.root_frame(), trace, Instant::now())
                    },
                    tx,
                    Waiter::ReadPage,
                );
            }
            ViewCommand::Perform { action, tx } => self.perform(action, tx),
            // `run` takes these.
            ViewCommand::Close(_) => {}
        }
    }

    /// Sends one request and files `waiter` under its id, or answers `tx` with
    /// why it could not be sent.
    fn ask<T>(
        &mut self,
        submit: impl FnOnce(
            &mut IsolatedSession,
            &mut Trace,
        ) -> Result<RequestId, ae_kernel::KernelError>,
        tx: ResultSender<T>,
        waiter: impl FnOnce(ResultSender<T>) -> Waiter,
    ) {
        match self.submit(submit) {
            Ok(id) => {
                self.waiting.insert(id, waiter(tx));
            }
            Err(error) => tx.send(Err(error)),
        }
    }

    fn submit(
        &mut self,
        submit: impl FnOnce(
            &mut IsolatedSession,
            &mut Trace,
        ) -> Result<RequestId, ae_kernel::KernelError>,
    ) -> Result<RequestId, EmbedError> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| failed("the view has no live document"))?;
        submit(session, &mut self.trace).map_err(|err| failed(err.to_string()))
    }

    fn ask_tree<T>(&mut self, tx: ResultSender<T>, waiter: impl FnOnce(ResultSender<T>) -> Waiter) {
        self.ask(
            |session, trace| {
                session.submit_accessibility(session.root_frame(), trace, Instant::now())
            },
            tx,
            waiter,
        );
    }

    /// Asks the page something the view wants to know itself.
    fn ask_page(&mut self, op: DomOp, waiter: Waiter) {
        let submitted = self.submit(|session, trace| {
            session.submit_dom(session.root_frame(), op, trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.waiting.insert(id, waiter);
        }
    }
}

mod input;
mod load;

impl View {
    /// Takes every answer that has arrived.
    fn collect_answers(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if self.waiting.is_empty() {
            return;
        }
        let mut settled = session.try_poll(&mut self.trace).unwrap_or_default();
        settled.extend(session.poll_deadline(Instant::now(), &mut self.trace));
        let unresponsive = session.is_frame_unresponsive(session.root_frame())
            && !self
                .waiting
                .values()
                .all(|waiter| matches!(waiter, Waiter::Load(_)));
        if unresponsive == self.responsive {
            self.responsive = !unresponsive;
            self.callbacks.notify(Notice::Responsive(self.responsive));
        }
        for answer in settled {
            let Some(waiter) = self.waiting.remove(&answer.id) else {
                continue;
            };
            self.answer(waiter, answer.result.map_err(|err| failed(err.to_string())));
        }
    }

    fn answer(&mut self, waiter: Waiter, result: Result<Outcome, EmbedError>) {
        match waiter {
            Waiter::Load(id) => self.loaded(id, result),
            Waiter::Settled => {}
            Waiter::FocusStops { backwards } => self.focus_stops(backwards, result),
            Waiter::Frame => {
                if let Ok(Outcome::Scroll(frame)) = result {
                    self.present(&frame);
                }
                self.refresh_state();
            }
            Waiter::Tick => self.ticked(result),
            Waiter::State => {
                if let Ok(Outcome::Dom(DomResult::State(state))) = result {
                    self.set_document_state(state);
                }
            }
            Waiter::FocusedValue => self.focused_value_answer(result),
            Waiter::PendingNavigation => {
                if let Ok(Outcome::Dom(DomResult::Navigation {
                    pending: Some(pending),
                })) = result
                {
                    self.page_navigates(&pending);
                }
            }
            Waiter::Location => {
                if let Ok(Outcome::Eval(outcome)) = result {
                    if let Some(frame) = &outcome.frame {
                        self.present(frame);
                    }
                    self.set_location(&outcome.value);
                }
            }
            Waiter::Input(waiter) => self.input_dispatched(waiter, result),
            Waiter::ClickTarget(waiter, reply) => self.click_target(waiter, reply, result),
            Waiter::Activation(waiter, reply) => self.activated(waiter, reply, result),
            Waiter::Evaluate(tx) => match result {
                Ok(Outcome::Eval(outcome)) => {
                    self.last_change = Instant::now();
                    if let Some(frame) = &outcome.frame {
                        self.present(frame);
                    }
                    tx.send(Ok(JsValue::from_renderer_string(outcome.value)));
                    self.refresh_state();
                }
                other => tx.send(Err(unexpected(other))),
            },
            Waiter::ReadPage(tx) => match result {
                Ok(Outcome::Text(text)) => tx.send(Ok(ExtractedPage {
                    url: self.page.url.clone(),
                    title: self.page.title.clone(),
                    text,
                })),
                other => tx.send(Err(unexpected(other))),
            },
            Waiter::SemanticTree(opts, tx) => tx.send(self.semantic_tree(opts, result)),
            Waiter::Snapshot(opts, tx) => {
                let snapshot = self
                    .semantic_tree(TreeOptions::default(), result)
                    .map(|tree| FrameAtomicSnapshot {
                        revision: tree.revision,
                        url: self.page.url.clone(),
                        tree,
                        frame: self.last_frame.clone().filter(|_| opts.include_pixels),
                    });
                tx.send(snapshot);
            }
            Waiter::ActionFrame(tx, summary) => match result {
                Ok(Outcome::Scroll(frame)) => {
                    self.present(&frame);
                    self.refresh_state();
                    tx.send(Ok(self.action_result(false, summary)));
                }
                other => tx.send(Err(unexpected(other))),
            },
            Waiter::ContextMenu { x, y } => {
                if let Ok(Outcome::Hit(hit)) = result {
                    let target = if !hit.found {
                        String::new()
                    } else if hit.dom_id.is_empty() {
                        hit.tag
                    } else {
                        format!("{}#{}", hit.tag, hit.dom_id)
                    };
                    self.callbacks
                        .notify(Notice::ContextMenu(ContextMenuRequest { target, x, y }));
                }
            }
            Waiter::HistoryProbe { id, delta, tx } => {
                self.history_probe_answer(id, delta, tx, result);
            }
            Waiter::HistoryStep { id, tx } => self.history_step_answer(id, tx, result),
        }
    }

    /// Records the focused element's value read after its state arrived.
    fn focused_value_answer(&mut self, result: Result<Outcome, EmbedError>) {
        if let Ok(Outcome::Dom(DomResult::Text { text })) = result
            && let Some(focused) = self.page.focused.as_mut()
            && focused.value != text
        {
            focused.value = text;
            self.callbacks.notify(Notice::PageState(self.page.clone()));
        }
    }

    fn semantic_tree(
        &self,
        opts: TreeOptions,
        result: Result<Outcome, EmbedError>,
    ) -> Result<SemanticTree, EmbedError> {
        let nodes = match result {
            Ok(Outcome::A11y(nodes)) => nodes,
            other => return Err(unexpected(other)),
        };
        Ok(SemanticTree {
            revision: self.sequence,
            nodes: nodes
                .into_iter()
                .filter(|node| !opts.outline_only || is_outline_role(&node.role))
                .take(opts.max_nodes)
                .map(|node| SemanticTreeNode {
                    value: node.description,
                    focusable: node.focused || is_focusable_role(&node.role),
                    role: node.role,
                    name: node.name,
                    x: node.x,
                    y: node.y,
                    width: node.width,
                    height: node.height,
                })
                .collect(),
        })
    }

    /// Hands a frame to the host.
    fn present(&mut self, outcome: &NavigationOutcome) {
        if let Some(session) = self.session.as_mut() {
            let _ = session.note_presented(outcome, &mut self.trace);
        }
        if outcome.pixels.is_empty() || outcome.width == 0 || outcome.height == 0 {
            return;
        }
        self.sequence = self.sequence.saturating_add(1);
        let same_size = self
            .last_frame
            .as_ref()
            .is_some_and(|last| (last.width, last.height) == (outcome.width, outcome.height));
        let damage = if same_size {
            FrameDamage {
                x: outcome.damage.x,
                y: outcome.damage.y,
                width: outcome.damage.width,
                height: outcome.damage.height,
            }
        } else {
            FrameDamage {
                x: 0,
                y: 0,
                width: outcome.width,
                height: outcome.height,
            }
        };
        let frame = DeliveredFrame {
            view_id: self.id,
            sequence: self.sequence,
            width: outcome.width,
            height: outcome.height,
            scale_milli: self.extent.scale_milli,
            damage,
            document_url: self.page.url.clone(),
            payload: FramePayload::CpuRgba8 {
                stride: outcome.width as usize * 4,
                bytes: Arc::from(outcome.pixels.as_slice()),
            },
        };
        self.last_frame = Some(frame.clone());
        if self.visible {
            self.sink.on_frame(frame);
        }
    }

    /// Gives a view that just became visible the frame it last rendered.
    fn deliver_last_frame(&mut self) {
        if !self.visible {
            return;
        }
        let Some(last) = self.last_frame.clone() else {
            return;
        };
        self.sequence = self.sequence.saturating_add(1);
        let mut frame = last;
        frame.sequence = self.sequence;
        frame.scale_milli = self.extent.scale_milli;
        frame.document_url.clone_from(&self.page.url);
        frame.damage = FrameDamage {
            x: 0,
            y: 0,
            width: frame.width,
            height: frame.height,
        };
        self.last_frame = Some(frame.clone());
        self.sink.on_frame(frame);
    }

    /// Milliseconds since the document was created.
    fn page_time(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Runs the page's timers and animations when they are due.
    fn tick(&mut self) {
        let due = self.next_tick.is_some_and(|at| at <= Instant::now());
        if !due || self.ticking || self.navigation_is_rendering() {
            return;
        }
        self.next_tick = None;
        let now = self.page_time();
        let submitted = self.submit(|session, trace| {
            session.submit_tick(session.root_frame(), now, false, trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.ticking = true;
            self.waiting.insert(id, Waiter::Tick);
        }
    }

    fn ticked(&mut self, result: Result<Outcome, EmbedError>) {
        self.ticking = false;
        let Ok(Outcome::Tick(outcome)) = result else {
            // The page is stuck or gone; the exit check and Stop deal with it.
            self.next_tick = Some(Instant::now() + HIDDEN_INTERVAL);
            return;
        };
        if let Some(frame) = &outcome.frame {
            self.present(frame);
        }
        if outcome.dom_mutations > 0 {
            self.last_change = Instant::now();
        }
        self.document.active_transitions = outcome.active_dom_animations;
        if outcome.callbacks_ran || outcome.dom_mutations > 0 {
            self.refresh_state();
        } else {
            self.schedule_tick();
        }
    }

    /// Asks the page for its state, which also says when it wants to run next.
    fn refresh_state(&mut self) {
        let now_ms = i64::try_from(self.page_time()).unwrap_or(i64::MAX);
        self.ask_page(DomOp::TakeNavigation, Waiter::PendingNavigation);
        let submitted = self.submit(|session, trace| {
            session.submit_eval(
                session.root_frame(),
                "String(location.href)",
                trace,
                Instant::now(),
            )
        });
        if let Ok(id) = submitted {
            self.waiting.insert(id, Waiter::Location);
        }
        self.ask_page(DomOp::State { now_ms }, Waiter::State);
    }

    fn set_document_state(&mut self, state: DocumentState) {
        let focused = state.focused_handle.map(|handle| FocusedElement {
            id: state.focused_id.clone(),
            tag: state.focused_tag.clone(),
            accepts_text: state.focused_is_text_entry || state.focused_is_editable,
            is_password: state.focused_is_password,
            value: self
                .page
                .focused
                .as_ref()
                .filter(|_| self.document.focused_handle == Some(handle))
                .map(|focused| focused.value.clone())
                .unwrap_or_default(),
        });
        let page = PageState {
            url: self.page.url.clone(),
            title: state.title.clone(),
            focused,
            scroll: (state.scroll_x, state.scroll_y),
        };
        if let Some(entry) = self.history.get_mut(self.position) {
            entry.scroll = page.scroll;
        }
        let read_value = state.focused_handle.is_some();
        self.document = state;
        if page != self.page {
            self.page = page;
            self.callbacks.notify(Notice::PageState(self.page.clone()));
        }
        if read_value {
            self.ask_page(
                DomOp::ReadText(TextSource::FocusedValue),
                Waiter::FocusedValue,
            );
        }
        self.schedule_tick();
    }

    /// Accepts the page's own idea of its URL when it could have got there
    /// without a load.
    ///
    /// Spec: WHATWG HTML §7.2.5 ("can have its URL rewritten").
    fn set_location(&mut self, href: &str) {
        let (Ok(new), Ok(committed)) = (Url::parse(href), Url::parse(&self.committed_url)) else {
            return;
        };
        if href == self.page.url || new.origin() != committed.origin() {
            return;
        }
        href.clone_into(&mut self.page.url);
        if let Some(entry) = self.history.get_mut(self.position) {
            href.clone_into(&mut entry.url);
        }
        self.callbacks.notify(Notice::PageState(self.page.clone()));
    }

    fn schedule_tick(&mut self) {
        let now = Instant::now();
        let animating = self.document.active_transitions || self.document.pending_animation_events;
        let deadline = if animating {
            Some(now + FRAME_INTERVAL)
        } else {
            self.document.next_wake_deadline_ms.map(|deadline| {
                let wait = u64::try_from(deadline)
                    .unwrap_or(0)
                    .saturating_sub(self.page_time());
                now + Duration::from_millis(wait).max(FRAME_INTERVAL)
            })
        };
        self.next_tick = deadline.map(|at| {
            if self.visible {
                at
            } else {
                at.max(now + HIDDEN_INTERVAL)
            }
        });
    }

    /// Tells the page about new geometry once nothing else is in flight, so the
    /// frame that answers is the frame of the new size.
    fn send_resize(&mut self) {
        if self.told == self.extent || !self.waiting.is_empty() || self.session.is_none() {
            return;
        }
        self.told = self.extent;
        let extent = self.extent;
        let submitted = self.submit(|session, trace| {
            session.submit_resize(session.root_frame(), extent, trace, Instant::now())
        });
        if let Ok(id) = submitted {
            self.waiting.insert(id, Waiter::Frame);
        }
    }

    /// Notices a renderer that died, which can happen while nothing is asked.
    fn check_renderer(&mut self) {
        let now = Instant::now();
        if now < self.next_exit_check {
            return;
        }
        self.next_exit_check = now + EXIT_POLL;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let exits = session.poll_exits(&mut self.trace).unwrap_or_default();
        let Some(exit) = exits.first().copied() else {
            return;
        };
        // Whoever waits on the dead process gets an error from the kernel.
        self.collect_answers();
        for (_, waiter) in std::mem::take(&mut self.waiting) {
            self.answer(waiter, Err(failed("the page's process ended")));
        }
        if let Some(session) = self.session.take() {
            let _ = session.shutdown();
        }
        self.site = None;
        self.ticking = false;
        self.next_tick = None;
        self.host.telemetry.set_renderer(self.id, None);
        self.callbacks.notify(Notice::Crash(CrashInfo {
            url: self.page.url.clone(),
            detail: match exit.code {
                Some(code) => format!("renderer exited with status {code}"),
                None => "renderer was killed".to_owned(),
            },
        }));
    }
}

fn unexpected(result: Result<Outcome, EmbedError>) -> EmbedError {
    match result {
        Err(error) => error,
        Ok(Outcome::Cancelled) => failed("the request was stopped"),
        Ok(_) => failed("the renderer answered something else"),
    }
}

fn is_focusable_role(role: &str) -> bool {
    matches!(
        role,
        "link" | "button" | "textbox" | "checkbox" | "radio" | "combobox"
    )
}

fn is_outline_role(role: &str) -> bool {
    matches!(
        role,
        "heading" | "link" | "button" | "textbox" | "main" | "navigation" | "dialog"
    )
}

fn empty_document_state() -> DocumentState {
    DocumentState {
        scroll_x: 0,
        scroll_y: 0,
        focused_handle: None,
        focused_id: String::new(),
        focused_tag: String::new(),
        focused_input_type: String::new(),
        focused_has_link: false,
        focused_is_password: false,
        focused_is_text_entry: false,
        focused_is_editable: false,
        has_selected_text: false,
        selected_fragments: 0,
        hovered_handle: None,
        active_transitions: false,
        pending_animation_events: false,
        next_wake_deadline_ms: None,
        title: String::new(),
        history_index: 0,
        history_length: 1,
    }
}
