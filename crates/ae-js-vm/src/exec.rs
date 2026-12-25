//! Tier 0 bytecode interpreter.
//!
//! Spec: ECMA-262 §6.1 (types), §7.1 (ToPrimitive, ToNumber, ToString, ToBoolean),
//! §7.2.15–§7.2.16 (equality), §9.1 (environment records), §10.2 (function objects),
//! §13–§15 (evaluation), §19–§22 and §25.4 (builtins used by the host), Annex B.2.
//! One script runs inside one [`ae_gc::GcHeap::mutate`] epoch. Object edges are
//! [`ae_gc::GcField`]s; NaN-box bits are rebuilt from those edges after a move.

use std::collections::VecDeque;
use std::fmt;

use ae_base::phase_trace::{self as trace_phase, Phase as TracePhase};
use ae_gc::cage::CompressedPtr;
use ae_gc::snapshot::SnapshotTypeRegistry;
use ae_gc::{
    ExternalHandle, ExternalTypeTag, FinalizationRegistryId, Gc, GcConfig, GcError, GcHeap,
    GcScope, HeapSnapshot,
};
use ae_jit_masm::thread_dispatch;
use ae_js_bytecode::{CompileError, Program, compile_module, compile_script, rebase};
use ae_js_syntax::{SyntaxError, parse_module, parse_script};

use crate::bigint::BigInt;
use crate::cell::{JsCell, KIND_ARRAY_BUFFER};
use crate::name::Name;
use crate::native;
use crate::value;
use crate::{DomHost, WebStorageHost};

pub(crate) const NO_DST: u32 = u32::MAX;
const ABSENT: u32 = u32::MAX;
const TYPE_NAME: &str = "aux.engine.JsCell";
const SIDE_MAGIC: &[u8; 8] = b"AEJSREAL";

/// Result of a script. `value` is the completion's JavaScript display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOutcome {
    /// Display text. Strings are their contents; numbers use ordinary JS spelling.
    pub value: String,
    /// `typeof` of the completion (ECMA-262 §13.5.3).
    pub type_of: String,
}

/// Script or host failure. Exceptions are caught values, not panics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmError {
    /// Parser rejected the source.
    Syntax(String),
    /// Bytecode compiler rejected the source.
    Compile(String),
    /// The host or the heap failed.
    Host(String),
    /// Module resolution failed before evaluation.
    Resolution(String),
    /// A JavaScript exception escaped the script.
    Exception {
        /// `name`
        name: String,
        /// `message`
        message: String,
    },
}

impl VmError {
    fn from_syntax(err: &SyntaxError) -> Self {
        if err.is_stack_exhausted() {
            Self::stack_exhausted()
        } else {
            Self::Syntax(err.to_string())
        }
    }

    fn from_compile(err: &CompileError) -> Self {
        if err.is_stack_exhausted() {
            Self::stack_exhausted()
        } else {
            Self::Compile(err.to_string())
        }
    }

    /// Source that nests more deeply than the native stack allows ran into an
    /// implementation limit, not a grammar rule, so it reports what script
    /// recursing too deeply reports.
    fn stack_exhausted() -> Self {
        Self::Exception {
            name: "RangeError".to_owned(),
            message: ae_base::stack::EXHAUSTED_MESSAGE.to_owned(),
        }
    }
}

impl fmt::Display for VmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => write!(f, "syntax error: {message}"),
            Self::Compile(message) => write!(f, "compile error: {message}"),
            Self::Host(message) => write!(f, "host error: {message}"),
            Self::Resolution(message) => write!(f, "resolution error: {message}"),
            Self::Exception { name, message } => {
                if message.is_empty() {
                    write!(f, "{name}")
                } else {
                    write!(f, "{name}: {message}")
                }
            }
        }
    }
}

impl std::error::Error for VmError {}

/// Cold heap image plus the realm side state that is not a `JsCell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealmSnapshot {
    bytes: Vec<u8>,
}

/// Tier 0 JIT entry: loop on-stack replacement and guarded straight-line
/// regions (SPEC.md §14).
///
/// Declared as a descendant of `exec` so the JIT entry gate reads the frame and
/// environment state through the interpreter's own privacy boundary instead of
/// widening it. Both mechanisms share one [`jit::JitState`] and one
/// [`Interp::jit_try_enter`] gate; `jit::deopt` owns the guarded region and its
/// Tier 0 resume.
pub mod jit;

/// Reads the source of a resolved module id for `import()` and `<script type="module">`.
pub(crate) type ModuleSourceLoader = Box<dyn Fn(&str) -> Result<String, String>>;

struct SavedModuleProgress {
    status: u8,
    dfs_ancestor: u32,
    pending: u32,
    cycle_root: u32,
    parents: Vec<u32>,
    order: Option<u32>,
    done: bool,
    has_tla: bool,
    body: Option<ae_gc::Root<JsCell>>,
    error_cell: Option<ae_gc::Root<JsCell>>,
    error_bits: u64,
}

struct SavedImportWaiter {
    watch: usize,
    promise: ae_gc::Root<JsCell>,
    phase: u8,
    result: usize,
}

#[derive(Default)]
struct PageModuleState {
    graph: Vec<crate::module_rec::PreparedModule>,
    mains: Vec<u32>,
    eval_pcs: Vec<u32>,
    envs: Vec<ae_gc::Root<JsCell>>,
    progress: Vec<SavedModuleProgress>,
    async_counter: u32,
    waiters: Vec<SavedImportWaiter>,
}

/// Lazy legacy `RegExp` static properties (`$1`-`$9`, `input`, `lastMatch`,
/// `lastParen`, `leftContext`, `rightContext`; ECMA-262 §B.2.4).
///
/// Stores a GC root to the most recent matched string and its capture spans so
/// hot `exec()`/`test()` loops never copy the subject string. Slots are
/// materialized on demand when read or when taking a [`RealmSnapshot`].
#[derive(Debug)]
pub(crate) struct PendingRegexpMatch {
    pub(crate) input: ae_gc::Root<JsCell>,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) groups: Vec<Option<(usize, usize)>>,
}

/// Realm-scoped backing store for legacy `RegExp` statics.
#[derive(Debug)]
pub(crate) struct RegexpStatics {
    pub(crate) slots: [String; 14],
    pub(crate) pending: Option<PendingRegexpMatch>,
    pub(crate) overridden: u16,
}

impl Default for RegexpStatics {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| String::new()),
            pending: None,
            overridden: 0,
        }
    }
}

impl RegexpStatics {
    pub(crate) fn from_slots(slots: [String; 14]) -> Self {
        Self {
            slots,
            pending: None,
            overridden: 0,
        }
    }

    pub(crate) fn materialized(&self, heap: &GcHeap) -> [String; 14] {
        let mut out = self.slots.clone();
        if let Some(pending) = &self.pending
            && let Some(ptr) = pending.input.compressed()
            && let Ok(cell) = heap.read_cell::<JsCell>(ptr)
        {
            let encoded;
            let units: &[u16] = if !cell.code_units_slice().is_empty() || cell.text().is_empty() {
                cell.code_units_slice()
            } else {
                encoded = cell.text().encode_utf16().collect::<Vec<u16>>();
                &encoded
            };
            for (slot, dst) in out.iter_mut().enumerate() {
                if self.overridden & (1u16 << slot) == 0 {
                    *dst = regexp_static_slot_from_units(
                        units,
                        pending.start,
                        pending.end,
                        &pending.groups,
                        slot,
                    );
                }
            }
        }
        out
    }
}

pub(crate) fn regexp_static_slot_from_units(
    units: &[u16],
    start: usize,
    end: usize,
    groups: &[Option<(usize, usize)>],
    slot: usize,
) -> String {
    let slice = |from: usize, to: usize| {
        let lo = from.min(units.len());
        let hi = to.clamp(lo, units.len());
        String::from_utf16_lossy(&units[lo..hi])
    };
    match slot {
        0..=8 => groups
            .get(slot + 1)
            .copied()
            .flatten()
            .map(|(s, e)| slice(s, e))
            .unwrap_or_default(),
        9 => String::from_utf16_lossy(units),
        10 => slice(start, end),
        11 => groups
            .iter()
            .skip(1)
            .rev()
            .find_map(|span| (*span).filter(|(s, e)| s < e).map(|(s, e)| slice(s, e)))
            .unwrap_or_default(),
        12 => slice(0, start),
        13 => slice(end, units.len()),
        _ => String::new(),
    }
}

/// What page code may compile from strings at run time.
///
/// Spec: CSP3 §4.4 (`EnsureCSPDoesNotBlockStringCompilation`) and §4.2 (inline
/// behavior of event handler attributes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodePolicy {
    /// `eval`, the `Function` constructors and string timers.
    pub eval: bool,
    /// `on…` content attributes.
    pub handlers: bool,
}

impl Default for CodePolicy {
    fn default() -> Self {
        Self {
            eval: true,
            handlers: true,
        }
    }
}

/// One JavaScript realm. Objects live in `heap`; symbols and bytecode live beside it.
pub struct Realm {
    heap: GcHeap,
    registry: SnapshotTypeRegistry,
    program: Program,
    symbols: Vec<Option<String>>,
    symbol_registry: Vec<(String, u32)>,
    bigints: Vec<BigInt>,
    regexp_statics: RegexpStatics,
    prng: u64,
    dispatch: Vec<u8>,
    dispatch_offsets: Vec<u32>,
    buffer_registry: FinalizationRegistryId,
    web_storage_host: Option<Box<dyn WebStorageHost>>,
    /// The embedder transport behind `fetch()` (WHATWG Fetch §5.6).
    fetch_host: Option<Box<dyn FetchHost>>,
    /// In-flight asynchronous `fetch()` / `XMLHttpRequest` operations (no GC refs).
    pending_fetches: fetch_api::PendingFetches,
    /// The embedder sink for `console` records. `None` drops them: the
    /// namespace object exists in every realm, but nothing captures output
    /// until [`Realm::install_console`] attaches a host.
    console_host: Option<Box<dyn ConsoleHost>>,
    /// The embedder document behind the `document` platform object. `None`
    /// means no DOM globals are exposed in this realm.
    dom_host: Option<Box<dyn DomHost>>,
    /// Reads a resolved module id when `import()` asks for a module that is
    /// not already in the active graph.
    module_loader: Option<ModuleSourceLoader>,
    /// What the page may compile from strings at run time.
    code_policy: CodePolicy,
    /// Reads the raw file bytes of a `type: "bytes"` module.
    module_byte_loader: Option<crate::module_rec::ModuleBytesLoader>,
    /// Path `import()` resolves against when the running code is a script.
    script_referrer: String,
    /// Persistent ES module graph shared across `<script type="module">` and
    /// dynamic `import()` on a web page (WHATWG HTML §8.1.6 module map).
    page_modules: PageModuleState,
    /// Document import map (WHATWG HTML §8.1.6.5).
    import_map: crate::import_map::ImportMap,
    instruction_fuel: u64,
    /// Shared host-settable interrupt flag checked at loop back-edges, call
    /// entry, and native iteration loops.
    interrupt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Optional cooperative wall-clock deadline checked between independent
    /// macrotasks and animation-frame callbacks (`None` in deterministic runs).
    task_deadline: Option<std::time::Instant>,
    /// Optional hard wall-clock deadline checked periodically during bytecode
    /// execution (`None` in deterministic runs).
    eval_deadline: Option<std::time::Instant>,
    /// Last `DomHost::layout_revision()` at which layout observers were
    /// evaluated, so idle ticks skip redundant observer & layout walks.
    last_observer_layout_rev: Option<u64>,
    has_animation_event_listeners: bool,
    /// Current document readiness state for the primary document
    /// (`"loading"`, `"interactive"`, or `"complete"`, WHATWG HTML §13.2.7).
    document_ready_state: &'static str,
    /// Whether `Location` navigation (`location.href = ...`, `assign`,
    /// `replace`) is allowed to schedule cross-origin document navigations
    /// via `pending_navigation` instead of throwing `SecurityError`.
    allow_cross_origin_navigation: bool,
    /// Latest JS-initiated non-fragment `Location` navigation requested by
    /// script, drained by the embedder (`take_pending_navigation`).
    pending_navigation: Option<crate::PendingLocationNavigation>,
    /// Host clock behind `performance.now()`/`performance.timeOrigin`
    /// (WHATWG HTML §8.6). It never enters the heap, so a snapshot carries no
    /// timing state.
    performance: perf_api::PerformanceClock,
    /// Persistent per-canvas 2D drawing state keyed by canvas element handle.
    canvas2d: std::collections::BTreeMap<u64, canvas2d::Canvas2dState>,
    /// Persistent per-realm `IndexedDB` partitions, open handles, and FIFO queue.
    idb: indexeddb::IdbState,
    /// Loop-OSR compiler, counters, and report (SPEC.md §14). Moved into the
    /// interpreter for one epoch and back out, so the report outlives `eval`.
    jit: jit::JitState,
    /// Persistent compiled-RegExp cache shared across script evaluations and
    /// event-loop ticks so production SPAs never recompile patterns per tick.
    regex_cache: crate::regex_cache::RegexCache,
}

impl fmt::Debug for Realm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Realm")
            .field("functions", &self.program.functions.len())
            .finish_non_exhaustive()
    }
}

impl Realm {
    /// Sets the per-eval bytecode instruction budget. `u64::MAX` (the default)
    /// disables fuel counting for live execution, which uses
    /// [`Self::interrupt_handle`] instead. Test and conformance harnesses set a
    /// finite budget to bound runaway programs deterministically.
    pub fn set_instruction_fuel(&mut self, fuel: u64) {
        self.instruction_fuel = fuel;
    }

    /// Returns a thread-safe handle a host watchdog or browser process can set
    /// to `true` to interrupt running script execution at the next loop
    /// back-edge, call entry, or native iteration loop.
    #[must_use]
    pub fn interrupt_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.interrupt)
    }

    /// Requests interruption of the current or next script execution.
    pub fn request_interrupt(&self) {
        self.interrupt
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Clears a pending interrupt request so subsequent evaluations can run.
    pub fn clear_interrupt(&self) {
        self.interrupt
            .store(false, std::sync::atomic::Ordering::Release);
    }

    /// Sets an optional cooperative wall-clock deadline checked between
    /// independent macrotasks (`timer_pump`) and animation-frame callbacks.
    /// `None` (the default) keeps execution strictly deterministic.
    pub fn set_task_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.task_deadline = deadline;
    }

    /// Sets an optional hard wall-clock deadline checked periodically inside
    /// bytecode execution (`charge_step`) so a single runaway handler yields
    /// with a host error instead of stalling an interactive probe.
    /// `None` (the default) keeps execution strictly deterministic.
    pub fn set_eval_deadline(&mut self, deadline: Option<std::time::Instant>) {
        self.eval_deadline = deadline;
    }

    /// Current DOM/style mutation epoch reported by the attached [`DomHost`]
    /// (`0` when no DOM host is installed).
    #[must_use]
    pub fn dom_mutation_epoch(&self) -> u64 {
        self.dom_host
            .as_deref()
            .map_or(0, DomHost::dom_mutation_epoch)
    }

    /// Configures whether cross-origin `Location` navigations (`location.href`,
    /// `assign`, `replace`) record a [`crate::PendingLocationNavigation`] for
    /// the embedder instead of throwing `SecurityError` (WHATWG HTML §7.2.4).
    pub fn set_allow_cross_origin_navigation(&mut self, allow: bool) {
        self.allow_cross_origin_navigation = allow;
    }

    /// Takes the most recent JS-initiated non-fragment `Location` navigation
    /// (`location.href = ...`, `location.assign`, `location.replace`,
    /// `location.reload`), if any (WHATWG HTML §7.2.4).
    #[must_use]
    pub fn take_pending_navigation(&mut self) -> Option<crate::PendingLocationNavigation> {
        self.pending_navigation.take()
    }

    /// Resets `document.readyState` back to `"loading"` and clears any stale
    /// pending navigation when the embedder loads a new HTML document into the
    /// realm (WHATWG HTML §13.2.7).
    pub fn reset_document_ready_state(&mut self) {
        self.document_ready_state = "loading";
        self.pending_navigation = None;
    }

    /// Earliest host timestamp (in milliseconds) at which the realm next needs
    /// a wakeup for queued `requestAnimationFrame` callbacks or pending timers,
    /// or `None` when the realm is completely idle.
    ///
    /// Spec: WHATWG HTML §8.1.7.2 (event loop) & §8.6 (timers).
    pub fn next_wake_deadline_ms(&mut self, now_ms: f64) -> Option<f64> {
        #[allow(clippy::cast_possible_truncation)]
        let now_i64 = if now_ms.is_finite() {
            now_ms.trunc().clamp(i64::MIN as f64, i64::MAX as f64) as i64
        } else {
            0
        };
        self.next_wake_deadline_i64(now_i64).map(|d| {
            if d == now_i64 {
                now_ms
            } else {
                #[allow(clippy::cast_precision_loss)]
                {
                    d as f64
                }
            }
        })
    }

    /// Earliest integer host timestamp (in milliseconds) at which the realm
    /// next needs a wakeup for queued `requestAnimationFrame` callbacks or
    /// pending timers, checked in a single interpreter epoch.
    ///
    /// Spec: WHATWG HTML §8.1.7.2 (event loop) & §8.6 (timers).
    pub fn next_wake_deadline_i64(&mut self, now_ms: i64) -> Option<i64> {
        self.with_interp(|vm| -> Result<Option<i64>, VmError> {
            if vm.has_pending_animation_frames_inner() {
                return Ok(Some(now_ms));
            }
            vm.timers_next_deadline()
                .map_err(|fail| vm.fail_to_vm(fail))
        })
        .ok()
        .flatten()
    }

    /// Runs due timers and one rendering update (`requestAnimationFrame`,
    /// layout observers, and pending document fonts) in a single interpreter
    /// epoch.
    ///
    /// Spec: WHATWG HTML §8.6 (timers) & "update the rendering".
    ///
    /// # Errors
    /// Returns [`VmError`] when the interpreter fails.
    pub fn tick_and_update_rendering(
        &mut self,
        now_ms: i64,
    ) -> Result<(timers::TimerOutcome, usize, bool), VmError> {
        self.with_interp(|vm| {
            let timers = vm.timer_pump(now_ms).map_err(|fail| vm.fail_to_vm(fail))?;
            #[allow(clippy::cast_precision_loss)]
            let now = now_ms as f64;
            let frames = vm
                .run_animation_frame_callbacks(now)
                .map_err(|fail| vm.fail_to_vm(fail))?;
            vm.deliver_layout_observers()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            let ready = vm
                .settle_document_fonts()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok((timers, frames, ready))
        })
    }

    /// Whether any CSS animation lifecycle event listener (`animationstart`,
    /// `animationiteration`, `animationend`, `animationcancel`, or legacy
    /// `webkitAnimation*`) has been registered in this realm.
    #[must_use]
    pub const fn has_animation_event_listeners(&self) -> bool {
        self.has_animation_event_listeners
    }

    /// Installs the loop-OSR body compiler used by later evaluations.
    ///
    /// Spec: SPEC.md §14 (loop OSR, tier-up and deopt). Without a compiler the
    /// interpreter never counts a backedge, so the default realm has no OSR
    /// cost. A compiler is consulted exactly once per discovered loop; the
    /// decision — compiled, or refused with a typed reason — is kept in
    /// [`Realm::osr_report`].
    pub fn set_loop_compiler(&mut self, compiler: Box<dyn jit::LoopCompiler>) {
        self.jit.set_compiler(compiler);
    }

    /// Installs a fresh compiler for code linked after this call. Functions
    /// already in the realm stay interpreted even when called by new code.
    /// This isolates a measured program from loops in its host or harness.
    ///
    /// Spec: Aux Engine §14 and §24, forced-tier execution.
    pub fn set_loop_compiler_for_new_scripts(&mut self, compiler: Box<dyn jit::LoopCompiler>) {
        self.jit
            .set_compiler_from(compiler, self.program.functions.len());
    }

    /// Removes the loop-OSR compiler and every compiled loop.
    pub fn clear_loop_compiler(&mut self) {
        self.jit.clear_compiler();
    }

    /// Replaces the loop-OSR thresholds.
    pub fn set_osr_config(&mut self, config: jit::OsrConfig) {
        self.jit.set_config(config);
    }

    /// Current loop-OSR thresholds.
    #[must_use]
    pub fn osr_config(&self) -> jit::OsrConfig {
        self.jit.config()
    }

    /// Everything the loop-OSR machinery observed so far.
    ///
    /// The report is not part of a [`RealmSnapshot`]: it describes one host's
    /// tiering history, not script state.
    #[must_use]
    pub fn osr_report(&self) -> &jit::OsrReport {
        self.jit.report()
    }

    /// Takes the loop-OSR report, leaving an empty one behind.
    pub fn take_osr_report(&mut self) -> jit::OsrReport {
        self.jit.take_report()
    }

    /// Production cage. The arm64 dispatch image is retained and snapshotted; it is not executed.
    ///
    /// # Errors
    /// The heap, the type registry, or bootstrap failed.
    pub fn new() -> Result<Self, VmError> {
        Self::with_config(GcConfig::default())
    }

    /// Same as [`Realm::new`] with an explicit cage.
    ///
    /// # Errors
    /// The heap, the type registry, or bootstrap failed.
    pub fn with_config(config: GcConfig) -> Result<Self, VmError> {
        let mut heap = GcHeap::with_config(config).map_err(host_gc)?;
        let mut registry = SnapshotTypeRegistry::new();
        registry.register_sync::<JsCell>(TYPE_NAME);
        let image = thread_dispatch(61).map_err(|err| VmError::Host(err.to_string()))?;
        let boot = heap.mutate(|mut scope| native::bootstrap(&mut scope).map_err(host_gc))?;
        register_roots(&mut heap, &boot)?;
        let buffer_registry = heap.mutate(|mut scope| scope.create_finalization_registry());
        Ok(Self {
            heap,
            registry,
            program: Program {
                constants: Vec::new(),
                functions: Vec::new(),
                main: 0,
            },
            symbols: vec![
                None,
                Some("Symbol.iterator".to_owned()),
                Some("Symbol.unscopables".to_owned()),
                Some("Symbol.toPrimitive".to_owned()),
                Some("Symbol.toStringTag".to_owned()),
                Some("Symbol.species".to_owned()),
                Some("Symbol.hasInstance".to_owned()),
                Some("Symbol.isConcatSpreadable".to_owned()),
                Some("Symbol.match".to_owned()),
                Some("Symbol.matchAll".to_owned()),
                Some("Symbol.replace".to_owned()),
                Some("Symbol.search".to_owned()),
                Some("Symbol.split".to_owned()),
                Some("Symbol.asyncIterator".to_owned()),
                Some("Symbol.dispose".to_owned()),
                Some("Symbol.asyncDispose".to_owned()),
            ],
            symbol_registry: Vec::new(),
            bigints: Vec::new(),
            regexp_statics: RegexpStatics::default(),
            prng: 0xA5A5_5A5A_0123_4567,
            dispatch: image.code,
            dispatch_offsets: image.handler_offsets,
            buffer_registry,
            web_storage_host: None,
            fetch_host: None,
            pending_fetches: fetch_api::PendingFetches::default(),
            console_host: None,
            dom_host: None,
            module_loader: None,
            code_policy: CodePolicy::default(),
            module_byte_loader: None,
            script_referrer: String::new(),
            page_modules: PageModuleState::default(),
            import_map: crate::import_map::ImportMap::default(),
            instruction_fuel: u64::MAX,
            interrupt: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            task_deadline: None,
            eval_deadline: None,
            last_observer_layout_rev: None,
            has_animation_event_listeners: false,
            document_ready_state: "loading",
            allow_cross_origin_navigation: false,
            pending_navigation: None,
            performance: perf_api::PerformanceClock::process(),
            canvas2d: std::collections::BTreeMap::new(),
            idb: indexeddb::IdbState::default(),
            jit: jit::JitState::default(),
            regex_cache: crate::regex_cache::RegexCache::new(),
        })
    }

    /// Installs the host that reads module source for `import()` and `<script type="module">`.
    pub fn set_module_loader(&mut self, loader: impl Fn(&str) -> Result<String, String> + 'static) {
        self.module_loader = Some(Box::new(loader));
    }

    /// Restricts what page code may compile from strings. The embedder's own
    /// [`Realm::eval`] is not page code and stays unrestricted.
    pub fn set_code_policy(&mut self, policy: CodePolicy) {
        self.code_policy = policy;
    }

    /// Installs the host that reads the raw file bytes of a `type: "bytes"`
    /// module. Bytes modules cannot use [`Realm::set_module_loader`] because
    /// their contents need not be valid UTF-8.
    pub fn set_module_byte_loader(
        &mut self,
        loader: impl Fn(&str) -> Result<Vec<u8>, String> + Send + 'static,
    ) {
        self.module_byte_loader = Some(Box::new(loader));
    }

    /// Sets the script path `import()` resolves relative specifiers against.
    pub fn set_script_referrer(&mut self, referrer: impl Into<String>) {
        self.script_referrer = referrer.into();
    }

    /// Parses and merges one `<script type="importmap">` JSON string into this
    /// realm's import map against `base_url`.
    ///
    /// Spec: WHATWG HTML §8.1.6.5 ("parse an import map string" and "merge
    /// existing and new import maps").
    ///
    /// # Errors
    /// Returns [`VmError::Exception`] (`TypeError`) when the JSON payload is
    /// malformed or violates the import map schema.
    pub fn register_import_map(&mut self, json: &str, base_url: &str) -> Result<(), VmError> {
        let parsed = crate::import_map::ImportMap::parse(json, base_url).map_err(|message| {
            VmError::Exception {
                name: "TypeError".to_owned(),
                message,
            }
        })?;
        self.import_map.merge(parsed);
        Ok(())
    }

    /// The current same-document session history position and length.
    ///
    /// # Errors
    /// Returns [`VmError`] when the interpreter cannot read the realm state.
    pub fn history_position(&mut self) -> Result<(u32, u32), VmError> {
        self.with_interp(|vm| {
            let (index, length) = vm
                .history_position_inner()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok((
                u32::try_from(index).unwrap_or(u32::MAX),
                u32::try_from(length).unwrap_or(u32::MAX),
            ))
        })
    }

    /// Sets the embedder base URL that relative `new URL(input)` resolves
    /// against (WHATWG URL §6.1.1, "base URL"). An empty string clears it, and
    /// every `URL` and `URLSearchParams` object later created observes it.
    ///
    /// # Errors
    /// Returns [`VmError::Host`] when `base` does not parse as an absolute URL
    /// or the hidden base slot cannot be written.
    pub fn set_url_base(&mut self, base: &str) -> Result<(), VmError> {
        let href = if base.is_empty() {
            String::new()
        } else {
            ae_url::Url::parse(base)
                .map_err(|error| VmError::Host(format!("invalid base URL: {error}")))?
                .href()
        };
        self.heap
            .mutate(|mut scope| {
                let cell = scope.handle_from_named_root::<JsCell>(native::URL_BASE_ROOT)?;
                scope.mutate_cell(cell, |cell, _| cell.assign_text(&href))
            })
            .map_err(host_gc)
    }

    /// Replaces the clock behind `performance.now()` and
    /// `performance.timeOrigin`.
    ///
    /// Spec: WHATWG HTML §8.6. `time_origin_ms` is the wall-clock Unix epoch
    /// millisecond instant the browsing context started; `now_ms` must return
    /// monotonic milliseconds elapsed since that instant. The default reads the
    /// host process clock (see [`Realm::new`]); a conformance harness installs a
    /// virtual source here so `DOMHighResTimeStamp` readings are reproducible.
    pub fn set_performance_clock(
        &mut self,
        time_origin_ms: f64,
        now_ms: impl Fn() -> f64 + Send + Sync + 'static,
    ) {
        self.performance =
            perf_api::PerformanceClock::host(time_origin_ms, std::sync::Arc::new(now_ms));
    }

    /// Installs `localStorage`, `sessionStorage`, and `Storage` in this realm.
    ///
    /// Spec: WHATWG HTML §12.2.1–3 and Web IDL §3.9. The host remains owned by
    /// the realm and is borrowed only while a script or host-native operation
    /// runs. Calling this again replaces the host while preserving the same
    /// JavaScript object identities, as required for `Window`'s `[SameObject]`
    /// storage attributes.
    ///
    /// # Errors
    /// Returns [`VmError::Host`] when platform object installation fails.
    pub fn install_web_storage(
        &mut self,
        mut host: Box<dyn WebStorageHost>,
    ) -> Result<(), VmError> {
        let already_installed = self
            .heap
            .mutate(|scope| {
                Ok(scope
                    .handle_from_named_root::<JsCell>(native::WEB_STORAGE_LOCAL_ROOT)
                    .is_ok())
            })
            .map_err(host_gc)?;
        if !already_installed {
            let installed = self
                .heap
                .mutate(|mut scope| native::install_web_storage(&mut scope).map_err(host_gc))?;
            self.heap
                .register_named_root(native::WEB_STORAGE_LOCAL_ROOT, &installed.local)
                .map_err(host_gc)?;
            self.heap
                .register_named_root(native::WEB_STORAGE_SESSION_ROOT, &installed.session)
                .map_err(host_gc)?;
        }
        if let Some(databases) = host.indexed_db() {
            self.idb.install_host(databases);
        }
        self.web_storage_host = Some(host);
        Ok(())
    }

    /// Installs the embedder transport backing `window.fetch(...)` (WHATWG Fetch §5.6).
    pub fn install_fetch_host(&mut self, host: Box<dyn FetchHost>) {
        self.fetch_host = Some(host);
    }

    /// Whether any asynchronous `fetch()` or `XMLHttpRequest` is still in flight.
    #[must_use]
    pub fn has_pending_fetches(&self) -> bool {
        !self.pending_fetches.is_empty()
            || self.fetch_host.as_ref().is_some_and(|h| h.has_pending())
    }

    /// Blocks up to `timeout` until the async `FetchHost` has events ready.
    ///
    /// Returns immediately with `false` when no async host is installed or no
    /// requests are pending.
    pub fn wait_for_networking(&mut self, timeout: std::time::Duration) -> bool {
        if !self.has_pending_fetches() {
            return false;
        }
        self.fetch_host
            .as_mut()
            .is_some_and(|h| h.wait_for_events(timeout))
    }

    /// Drains ready asynchronous network events into the realm and runs the
    /// microtask checkpoint when at least one event was delivered.
    ///
    /// # Errors
    /// Returns [`VmError`] if the interpreter or heap fails while dispatching.
    pub fn poll_networking(&mut self) -> Result<usize, VmError> {
        if !self.has_pending_fetches() {
            return Ok(0);
        }
        let Some(mut host) = self.fetch_host.take() else {
            return Ok(0);
        };
        let events = host.poll();
        self.fetch_host = Some(host);
        if events.is_empty() {
            return Ok(0);
        }
        self.with_interp(|vm| {
            let count = vm
                .dispatch_fetch_events(events)
                .map_err(|fail| vm.fail_to_vm(fail))?;
            if count > 0 {
                let _ = vm.drain_microtasks();
            }
            Ok(count)
        })
    }

    /// Installs a global `document` and the DOM wrapper prototypes for `host`.
    ///
    /// Spec: WHATWG HTML §7.3 (`Window.document`) and WHATWG DOM §4. The realm
    /// owns capability objects, receiver checks, wrapper identity, and error
    /// translation; `host` owns the tree and interprets every handle. When no
    /// host is installed the global does not exist.
    ///
    /// `documentElement` and `body` are prototype accessors even when the
    /// current tree has no element child; the getter answers `null` in that
    /// state and continues to track later parser or script mutations. The
    /// wrapper cache is rooted on the heap, so a handle keeps the
    /// same JavaScript object for the life of the realm.
    ///
    /// This lane has no `innerHTML` or layout. Selector queries are host services.
    /// Events are owned by
    /// the VM: listeners and event objects live on the heap, and the host is
    /// consulted only for `Node.parentNode` while building the dispatch path.
    ///
    /// # Errors
    /// Returns [`VmError::Host`] when the DOM is already installed, or when
    /// platform object installation fails.
    pub fn install_dom(&mut self, host: Box<dyn DomHost>) -> Result<(), VmError> {
        let already_installed = self
            .heap
            .mutate(|scope| {
                Ok(scope
                    .handle_from_named_root::<JsCell>(native::DOM_DOCUMENT_ROOT)
                    .is_ok())
            })
            .map_err(host_gc)?;
        if already_installed {
            return Err(VmError::Host(
                "DOM is already installed in this realm".to_owned(),
            ));
        }
        let mut host = host;
        let document_handle = host.handle_of_document();
        let installed = self.heap.mutate(|mut scope| {
            native::install_dom(&mut scope, document_handle).map_err(host_gc)
        })?;
        self.heap
            .register_named_root(native::DOM_DOCUMENT_ROOT, &installed.document)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_CACHE_ROOT, &installed.cache)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_NODE_PROTO_ROOT, &installed.node_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_ELEMENT_PROTO_ROOT, &installed.element_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_HTML_ELEMENT_PROTO_ROOT,
                &installed.html_element_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_HTML_DIV_PROTO_ROOT, &installed.html_div_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_HTML_SPAN_PROTO_ROOT, &installed.html_span_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_HTML_UNKNOWN_PROTO_ROOT,
                &installed.html_unknown_proto,
            )
            .map_err(host_gc)?;
        for (name, proto) in &installed.html_interfaces {
            self.heap
                .register_named_root(*name, proto)
                .map_err(host_gc)?;
        }
        self.heap
            .register_named_root(
                native::DOM_CHARACTER_DATA_PROTO_ROOT,
                &installed.character_data_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_TEXT_PROTO_ROOT, &installed.text_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_DOCUMENT_PROTO_ROOT, &installed.document_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_FRAGMENT_PROTO_ROOT, &installed.fragment_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_SHADOW_ROOT_PROTO_ROOT,
                &installed.shadow_root_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_STYLE_SHEET_LIST_PROTO_ROOT,
                &installed.style_sheet_list_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_STYLE_SHEET_PROTO_ROOT,
                &installed.style_sheet_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_COMMENT_PROTO_ROOT, &installed.comment_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_PI_PROTO_ROOT, &installed.pi_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_ANIMATION_EVENT_PROTO_ROOT,
                &installed.animation_event_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_DOCTYPE_PROTO_ROOT, &installed.doctype_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_TOKEN_LIST_PROTO_ROOT,
                &installed.token_list_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_TOKEN_LIST_CACHE_ROOT,
                &installed.token_list_cache,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_IMPLEMENTATION_PROTO_ROOT,
                &installed.implementation_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_IMPLEMENTATION_ROOT, &installed.implementation)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_PARSER_PROTO_ROOT, &installed.parser_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_RANGE_PROTO_ROOT, &installed.range_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_RANGE_CACHE_ROOT, &installed.range_cache)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_NODE_ITERATOR_PROTO_ROOT,
                &installed.node_iterator_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_STATIC_RANGE_PROTO_ROOT,
                &installed.static_range_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_MUTATION_OBSERVER_PROTO_ROOT,
                &installed.mutation_observer_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_MUTATION_RECORD_PROTO_ROOT,
                &installed.mutation_record_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_OBSERVERS_ROOT, &installed.observers)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_RECT_LIST_PROTO_ROOT, &installed.rect_list_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_NODE_LIST_PROTO_ROOT, &installed.node_list_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_HTML_COLLECTION_PROTO_ROOT,
                &installed.html_collection_proto,
            )
            .map_err(host_gc)?;
        for (root, proto) in [
            (
                native::DOM_HTML_OPTIONS_COLLECTION_PROTO_ROOT,
                &installed.html_options_collection_proto,
            ),
            (
                native::DOM_HTML_ALL_COLLECTION_PROTO_ROOT,
                &installed.html_all_collection_proto,
            ),
            (
                native::DOM_RADIO_NODE_LIST_PROTO_ROOT,
                &installed.radio_node_list_proto,
            ),
            (
                native::DOM_STRING_LIST_PROTO_ROOT,
                &installed.string_list_proto,
            ),
        ] {
            self.heap
                .register_named_root(root, proto)
                .map_err(host_gc)?;
        }
        for (root, proto) in [
            (native::DOM_HTML_FORM_PROTO_ROOT, &installed.html_form_proto),
            (
                native::DOM_HTML_FORM_CONTROLS_PROTO_ROOT,
                &installed.html_form_controls_proto,
            ),
            (
                native::DOM_HTML_INPUT_PROTO_ROOT,
                &installed.html_input_proto,
            ),
            (
                native::DOM_HTML_TEXTAREA_PROTO_ROOT,
                &installed.html_textarea_proto,
            ),
            (
                native::DOM_HTML_SELECT_PROTO_ROOT,
                &installed.html_select_proto,
            ),
            (
                native::DOM_HTML_OPTION_PROTO_ROOT,
                &installed.html_option_proto,
            ),
            (
                native::DOM_HTML_BUTTON_PROTO_ROOT,
                &installed.html_button_proto,
            ),
            (
                native::DOM_HTML_FIELDSET_PROTO_ROOT,
                &installed.html_fieldset_proto,
            ),
            (native::DOM_FORM_DATA_PROTO_ROOT, &installed.form_data_proto),
        ] {
            self.heap
                .register_named_root(root, proto)
                .map_err(host_gc)?;
        }
        self.heap
            .register_named_root(native::WEB_STORAGE_LOCAL_ROOT, &installed.web_storage_local)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::WEB_STORAGE_SESSION_ROOT,
                &installed.web_storage_session,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_TREE_WALKER_PROTO_ROOT,
                &installed.tree_walker_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_ATTR_PROTO_ROOT, &installed.attr_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_NAMED_NODE_MAP_PROTO_ROOT,
                &installed.named_node_map_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_STRING_MAP_PROTO_ROOT,
                &installed.string_map_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_STYLE_PROTO_ROOT, &installed.style_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_EVENT_PROTO_ROOT, &installed.event_proto)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_CUSTOM_EVENT_PROTO_ROOT,
                &installed.custom_event_proto,
            )
            .map_err(host_gc)?;
        for (root, proto) in [
            (native::DOM_UI_EVENT_PROTO_ROOT, &installed.ui_event_proto),
            (
                native::DOM_FOCUS_EVENT_PROTO_ROOT,
                &installed.focus_event_proto,
            ),
            (
                native::DOM_MOUSE_EVENT_PROTO_ROOT,
                &installed.mouse_event_proto,
            ),
            (
                native::DOM_WHEEL_EVENT_PROTO_ROOT,
                &installed.wheel_event_proto,
            ),
            (
                native::DOM_KEYBOARD_EVENT_PROTO_ROOT,
                &installed.keyboard_event_proto,
            ),
            (
                native::DOM_COMPOSITION_EVENT_PROTO_ROOT,
                &installed.composition_event_proto,
            ),
            (
                native::DOM_INPUT_EVENT_PROTO_ROOT,
                &installed.input_event_proto,
            ),
            (
                native::DOM_ERROR_EVENT_PROTO_ROOT,
                &installed.error_event_proto,
            ),
            (
                native::DOM_TOUCH_EVENT_PROTO_ROOT,
                &installed.touch_event_proto,
            ),
            (
                native::DOM_TRANSITION_EVENT_PROTO_ROOT,
                &installed.transition_event_proto,
            ),
            (
                native::DOM_BEFORE_UNLOAD_PROTO_ROOT,
                &installed.before_unload_proto,
            ),
            (
                native::DOM_DRAG_EVENT_PROTO_ROOT,
                &installed.drag_event_proto,
            ),
            (
                native::DOM_HASH_CHANGE_PROTO_ROOT,
                &installed.hash_change_proto,
            ),
            (
                native::DOM_MESSAGE_EVENT_PROTO_ROOT,
                &installed.message_event_proto,
            ),
            (
                native::DOM_STORAGE_EVENT_PROTO_ROOT,
                &installed.storage_event_proto,
            ),
            (
                native::DOM_TEXT_EVENT_PROTO_ROOT,
                &installed.text_event_proto,
            ),
            (
                native::DOM_DEVICE_MOTION_PROTO_ROOT,
                &installed.device_motion_proto,
            ),
            (
                native::DOM_DEVICE_ORIENTATION_PROTO_ROOT,
                &installed.device_orientation_proto,
            ),
            (
                native::DOM_XML_DOCUMENT_PROTO_ROOT,
                &installed.xml_document_proto,
            ),
        ] {
            self.heap
                .register_named_root(root, proto)
                .map_err(host_gc)?;
        }
        self.heap
            .register_named_root(
                native::DOM_EVENT_TARGET_PROTO_ROOT,
                &installed.event_target_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_EXCEPTION_PROTO_ROOT,
                &installed.dom_exception_proto,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_LISTENERS_ROOT, &installed.listeners)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_LAST_ERROR_ROOT, &installed.last_error)
            .map_err(host_gc)?;
        self.heap
            .register_named_root(
                native::DOM_CLICK_IN_PROGRESS_ROOT,
                &installed.click_in_progress,
            )
            .map_err(host_gc)?;
        self.heap
            .register_named_root(native::DOM_EVENT_HANDLER_ROOT, &installed.event_handlers)
            .map_err(host_gc)?;
        self.dom_host = Some(host);
        Ok(())
    }

    /// Parse, compile, link, and run `source`.
    ///
    /// Linking is append-only and is kept when the script throws. A compile error links nothing.
    ///
    /// # Errors
    /// Syntax, compile, exception, or host failure.
    pub fn eval(&mut self, source: &str) -> Result<EvalOutcome, VmError> {
        let script = {
            let _compile_span = trace_phase::span(TracePhase::ScriptCompile);
            parse_script(source).map_err(|err| VmError::from_syntax(&err))?
        };
        self.eval_script(script)
    }

    /// Parse `source` as a module, then compile, link, and run it.
    ///
    /// The module goal is strict, reserves `await` as a binding name, and
    /// allows `using` at the top level. Use [`Self::eval_modules`] to supply
    /// additional source files for static imports and re-exports.
    ///
    /// # Errors
    /// Syntax, compile, exception, or host failure.
    pub fn eval_module(&mut self, source: &str) -> Result<EvalOutcome, VmError> {
        self.eval_modules(&[("<module>".to_owned(), source.to_owned())], "<module>")
    }

    /// Loads, instantiates, and evaluates the module graph whose entry id is
    /// `entry`. Each pair is `(id, source)`. Relative specifiers resolve
    /// against the importing module's id.
    ///
    /// # Errors
    /// Syntax, resolution, compile, exception, or host failure.
    pub fn eval_modules(
        &mut self,
        modules: &[(String, String)],
        entry: &str,
    ) -> Result<EvalOutcome, VmError> {
        let compile_span = trace_phase::span(TracePhase::ScriptCompile);
        // Duplicate exported names are an early SyntaxError and do not require
        // the requested module to exist (ECMA-262 §16.2.1.1).
        if let Some((_, source)) = modules.iter().find(|(id, _)| id == entry) {
            let entry_script = parse_module(source).map_err(|err| VmError::from_syntax(&err))?;
            compile_module(&entry_script).map_err(|err| VmError::from_compile(&err))?;
        }
        // The byte loader is borrowed only for graph construction; dynamic
        // `import()` needs it again from inside the interpreter.
        let prepared = {
            let byte_loader = self.module_byte_loader.take();
            let graph = crate::module_rec::prepare_graph(modules, entry, byte_loader.as_ref());
            self.module_byte_loader = byte_loader;
            graph.map_err(|err| {
                let entry_syntax = err.message.starts_with(&format!("{entry}:"))
                    && err.message.contains("syntax error");
                if entry_syntax {
                    VmError::Syntax(err.message)
                } else {
                    VmError::Resolution(err.message)
                }
            })?
        };
        let entry_index = prepared
            .iter()
            .position(|module| module.id == entry)
            .ok_or_else(|| {
                VmError::Resolution(format!("entry module '{entry}' is not in the graph"))
            })?;
        let mut mains = Vec::new();
        let mut eval_pcs = Vec::new();
        for module in &prepared {
            let compiled = compile_module(&module.script).map_err(|err| {
                if module.id == entry {
                    VmError::Compile(err.to_string())
                } else {
                    VmError::Resolution(err.to_string())
                }
            })?;
            let main = link(&mut self.program, compiled.program)?;
            mains.push(main);
            eval_pcs.push(compiled.eval_pc);
        }
        drop(compile_span);
        let _run_span = trace_phase::span(TracePhase::ScriptRun);
        self.with_interp_raw(false, move |vm| {
            vm.module_graph = prepared;
            vm.module_mains = mains;
            vm.module_eval_pcs = eval_pcs;
            let ran = (|| {
                vm.install_module_envs()?;
                vm.instantiate_modules()?;
                vm.evaluate_module(entry_index)?;
                vm.drain_microtasks()?;
                Ok(())
            })();
            match ran {
                Ok(()) => vm.module_outcome(),
                Err(fail) => Err(vm.fail_to_vm(fail)),
            }
        })
    }

    /// Evaluates one page module (`<script type="module">`), persisting its
    /// module record, environment, and exports in the realm's module map so
    /// subsequent `<script type="module">` elements and dynamic `import()`
    /// calls share one graph.
    ///
    /// Spec: WHATWG HTML §8.1.6 ("module map" & "fetch a module script graph").
    ///
    /// # Errors
    /// Syntax, resolution, compile, exception, or host failure.
    pub fn eval_page_module(
        &mut self,
        entry_id: &str,
        inline_source: Option<&str>,
    ) -> Result<EvalOutcome, VmError> {
        let entry_owned = entry_id.to_owned();
        let inline_owned = inline_source.map(str::to_owned);
        let _run_span = trace_phase::span(TracePhase::ScriptRun);
        self.with_interp_raw(true, move |vm| {
            vm.run_page_module(&entry_owned, inline_owned.as_deref())
        })
    }

    fn eval_script(&mut self, script: ae_js_syntax::Script) -> Result<EvalOutcome, VmError> {
        let main = {
            let _compile_span = trace_phase::span(TracePhase::ScriptCompile);
            let compiled = compile_script(&script).map_err(|err| VmError::from_compile(&err))?;
            link(&mut self.program, compiled)?
        };
        let _run_span = trace_phase::span(TracePhase::ScriptRun);
        self.with_interp(move |vm| {
            let outcome = vm.run(main)?;
            vm.idb_collect_after_burst()
                .map_err(|fail| vm.fail_to_vm(fail))?;
            Ok(outcome)
        })
    }

    /// Runs every timer due at or before `now_ms`.
    ///
    /// Spec: WHATWG HTML §8.6.1 and §8.4. The embedder owns the clock: this is
    /// the only way a `setTimeout`/`setInterval` callback runs, so a harness
    /// that pumps fixed instants is reproducible. `now_ms` is monotonic for
    /// timer purposes; a value behind the last pump is clamped forward.
    ///
    /// Callbacks run with the realm's global object as `this`, in
    /// `(deadline, id)` order, and each one is followed by a microtask
    /// checkpoint. An uncaught callback exception is reported in
    /// [`TimerOutcome::errors`] and does not stop the pump; a host failure
    /// aborts it.
    ///
    /// # Errors
    /// The interpreter could not be set up or the heap failed.
    pub fn run_due_timers(&mut self, now_ms: i64) -> Result<TimerOutcome, VmError> {
        let _run_span = trace_phase::span(TracePhase::ScriptRun);
        self.with_interp(|vm| match vm.timer_pump(now_ms) {
            Ok(outcome) => Ok(outcome),
            Err(fail) => Err(vm.fail_to_vm(fail)),
        })
    }

    /// The earliest pending timer deadline, or `None` when the queue is empty.
    ///
    /// A deterministic event-loop pump advances its clock to this instant and
    /// calls [`Realm::run_due_timers`], so no wall-clock sleeping is needed.
    ///
    /// # Errors
    /// The interpreter could not be set up or the heap failed.
    pub fn next_timer_deadline(&mut self) -> Result<Option<i64>, VmError> {
        self.with_interp(|vm| match vm.timers_next_deadline() {
            Ok(deadline) => Ok(deadline),
            Err(fail) => Err(vm.fail_to_vm(fail)),
        })
    }

    /// Runs `run` with one live interpreter over this realm's heap.
    ///
    /// The realm's side state moves into the interpreter and every host object
    /// moves back out, so a nested host call during the epoch (a timer, a DOM
    /// listener, `import()`) sees the same realm. Script, module, and timer
    /// evaluation differ only in the closure; a setup failure restores the
    /// host objects exactly as a successful epoch would.
    fn with_interp<T>(
        &mut self,
        run: impl for<'gc> FnOnce(&mut Interp<'gc>) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        self.with_interp_raw(true, run)
    }

    #[allow(clippy::too_many_lines)]
    fn with_interp_raw<T>(
        &mut self,
        preserve_modules: bool,
        run: impl for<'gc> FnOnce(&mut Interp<'gc>) -> Result<T, VmError>,
    ) -> Result<T, VmError> {
        let program = std::mem::replace(
            &mut self.program,
            Program {
                constants: Vec::new(),
                functions: Vec::new(),
                main: 0,
            },
        );
        let symbols = std::mem::take(&mut self.symbols);
        let symbol_registry = std::mem::take(&mut self.symbol_registry);
        let bigints = std::mem::take(&mut self.bigints);
        let regexp_statics = std::mem::take(&mut self.regexp_statics);
        let prng = self.prng;
        let buffer_registry = self.buffer_registry;
        let mut web_storage_host = self.web_storage_host.take();
        let mut fetch_host = self.fetch_host.take();
        let mut pending_fetches = std::mem::take(&mut self.pending_fetches);
        let mut console_host = self.console_host.take();
        let mut dom_host = self.dom_host.take();
        let mut module_loader = self.module_loader.take();
        let mut module_byte_loader = self.module_byte_loader.take();
        let script_referrer = self.script_referrer.clone();
        let import_map = std::mem::take(&mut self.import_map);
        let mut page_modules = if preserve_modules {
            Some(std::mem::take(&mut self.page_modules))
        } else {
            None
        };
        let instruction_fuel = self.instruction_fuel;
        let interrupt = std::sync::Arc::clone(&self.interrupt);
        let code_policy = self.code_policy;
        let task_deadline = self.task_deadline;
        let eval_deadline = self.eval_deadline;
        let last_observer_layout_rev = self.last_observer_layout_rev;
        let has_animation_event_listeners = self.has_animation_event_listeners;
        let document_ready_state = self.document_ready_state;
        let allow_cross_origin_navigation = self.allow_cross_origin_navigation;
        let mut pending_navigation = self.pending_navigation.take();
        let gc_epoch = self.heap.relocation_epoch();
        let performance = self.performance.clone();
        let mut canvas2d = Some(std::mem::take(&mut self.canvas2d));
        let mut idb = Some(std::mem::take(&mut self.idb));
        let mut jit = Some(std::mem::take(&mut self.jit));
        let mut regex_cache = Some(std::mem::take(&mut self.regex_cache));
        let packed = self.heap.mutate(|scope| {
            let mut vm = Interp::boot(
                scope,
                program,
                symbols,
                symbol_registry,
                bigints,
                regexp_statics,
                prng,
                buffer_registry,
            )?;
            vm.web_storage_host = web_storage_host.take();
            vm.fetch_host = fetch_host.take();
            vm.pending_fetches = std::mem::take(&mut pending_fetches);
            vm.console_host = console_host.take();
            vm.dom_host = dom_host.take();
            vm.module_loader = module_loader.take();
            vm.code_policy = code_policy;
            vm.module_byte_loader = module_byte_loader.take();
            vm.script_referrer = script_referrer;
            vm.import_map = import_map;
            vm.module_parent = Some(vm.lexical);
            vm.fuel = instruction_fuel;
            vm.interrupt = interrupt;
            vm.task_deadline = task_deadline;
            vm.eval_deadline = eval_deadline;
            vm.last_observer_layout_rev = last_observer_layout_rev;
            vm.has_animation_event_listeners = has_animation_event_listeners;
            vm.document_ready_state = document_ready_state;
            vm.allow_cross_origin_navigation = allow_cross_origin_navigation;
            vm.pending_navigation = pending_navigation.take();
            vm.gc_epoch = gc_epoch;
            vm.performance = performance;
            vm.canvas2d = canvas2d.take().unwrap_or_default();
            vm.idb = idb.take().unwrap_or_default();
            vm.jit = jit.take().unwrap_or_default();
            vm.regex_cache = regex_cache.take().unwrap_or_default();
            if let Some(saved) = page_modules.as_mut() {
                vm.module_graph = std::mem::take(&mut saved.graph);
                vm.module_mains = std::mem::take(&mut saved.mains);
                vm.module_eval_pcs = std::mem::take(&mut saved.eval_pcs);
                vm.module_async_counter = saved.async_counter;
                for root in &saved.envs {
                    vm.module_envs
                        .push(vm.scope.handle_from_root(root).map_err(host_gc)?);
                }
                for entry in &saved.progress {
                    let body = entry
                        .body
                        .as_ref()
                        .map(|r| vm.scope.handle_from_root(r))
                        .transpose()
                        .map_err(host_gc)?;
                    let error = match (&entry.error_cell, entry.error_bits) {
                        (Some(r), _) => Some(Val::from_cell(
                            vm.scope.handle_from_root(r).map_err(host_gc)?,
                        )),
                        (None, bits) if bits != 0 => Some(Val::from_parts(bits, None)),
                        _ => None,
                    };
                    vm.module_progress.push(ModuleProgress {
                        status: entry.status,
                        dfs_ancestor: entry.dfs_ancestor,
                        pending: entry.pending,
                        cycle_root: entry.cycle_root,
                        parents: entry.parents.clone(),
                        order: entry.order,
                        done: entry.done,
                        has_tla: entry.has_tla,
                        body,
                        error,
                    });
                }
                for w in &saved.waiters {
                    vm.module_import_waiters.push((
                        w.watch,
                        vm.scope.handle_from_root(&w.promise).map_err(host_gc)?,
                        w.phase,
                        w.result,
                    ));
                }
            }
            let result = run(&mut vm);
            if matches!(&result, Err(VmError::Host(_))) {
                vm.idb.cut = true;
                let _ = vm.idb_checkpoint();
                let _ = vm.idb_poll();
            }
            let saved_out: Result<Option<PageModuleState>, VmError> = if preserve_modules {
                (|| {
                    let mut envs = page_modules.take().map(|s| s.envs).unwrap_or_default();
                    for env in vm.module_envs.iter().skip(envs.len()) {
                        envs.push(vm.scope.root(*env).map_err(host_gc)?);
                    }
                    let mut progress = Vec::with_capacity(vm.module_progress.len());
                    for p in &vm.module_progress {
                        let body = p
                            .body
                            .map(|c| vm.scope.root(c))
                            .transpose()
                            .map_err(host_gc)?;
                        let (error_cell, error_bits) = match p.error {
                            Some(v) if v.cell.is_some() => (
                                v.cell
                                    .map(|c| vm.scope.root(c))
                                    .transpose()
                                    .map_err(host_gc)?,
                                0,
                            ),
                            Some(v) => (None, v.bits),
                            None => (None, 0),
                        };
                        progress.push(SavedModuleProgress {
                            status: p.status,
                            dfs_ancestor: p.dfs_ancestor,
                            pending: p.pending,
                            cycle_root: p.cycle_root,
                            parents: p.parents.clone(),
                            order: p.order,
                            done: p.done,
                            has_tla: p.has_tla,
                            body,
                            error_cell,
                            error_bits,
                        });
                    }
                    let mut waiters = Vec::with_capacity(vm.module_import_waiters.len());
                    for (watch, p_cell, phase, res_idx) in &vm.module_import_waiters {
                        waiters.push(SavedImportWaiter {
                            watch: *watch,
                            promise: vm.scope.root(*p_cell).map_err(host_gc)?,
                            phase: *phase,
                            result: *res_idx,
                        });
                    }
                    Ok(Some(PageModuleState {
                        graph: std::mem::take(&mut vm.module_graph),
                        mains: std::mem::take(&mut vm.module_mains),
                        eval_pcs: std::mem::take(&mut vm.module_eval_pcs),
                        envs,
                        progress,
                        async_counter: vm.module_async_counter,
                        waiters,
                    }))
                })()
            } else {
                Ok(None)
            };
            let (result, saved_out) = match saved_out {
                Ok(saved) => (result, saved),
                Err(err) => (result.and(Err(err)), None),
            };
            let program = std::mem::replace(
                &mut vm.program,
                std::rc::Rc::new(Program {
                    constants: Vec::new(),
                    functions: Vec::new(),
                    main: 0,
                }),
            );
            let program = std::rc::Rc::try_unwrap(program).unwrap_or_else(|rc| (*rc).clone());
            let import_map_out = std::mem::take(&mut vm.import_map);
            Ok((
                result,
                program,
                import_map_out,
                vm.symbols,
                vm.symbol_registry,
                vm.bigints,
                vm.regexp_statics,
                vm.prng,
                vm.web_storage_host.take(),
                vm.fetch_host.take(),
                std::mem::take(&mut vm.pending_fetches),
                vm.console_host.take(),
                vm.dom_host.take(),
                vm.module_loader.take(),
                vm.module_byte_loader.take(),
                vm.canvas2d,
                vm.idb,
                vm.jit,
                vm.regex_cache,
                vm.last_observer_layout_rev,
                vm.has_animation_event_listeners,
                vm.document_ready_state,
                vm.pending_navigation.take(),
                saved_out,
            ))
        });
        match packed {
            Ok((
                result,
                program,
                import_map_out,
                symbols,
                symbol_registry,
                bigints,
                regexp_statics,
                prng,
                host,
                fetch,
                pending_fetches_out,
                console,
                dom,
                loader,
                byte_loader,
                canvas2d_out,
                idb_out,
                jit,
                regex_cache_out,
                last_observer_layout_rev_out,
                has_animation_event_listeners_out,
                document_ready_state_out,
                pending_navigation_out,
                saved_out,
            )) => {
                self.program = program;
                self.import_map = import_map_out;
                self.symbols = symbols;
                self.symbol_registry = symbol_registry;
                self.bigints = bigints;
                self.regexp_statics = regexp_statics;
                self.prng = prng;
                self.web_storage_host = host.or(web_storage_host);
                self.fetch_host = fetch.or(fetch_host);
                self.pending_fetches = pending_fetches_out;
                self.console_host = console.or(console_host);
                self.dom_host = dom.or(dom_host);
                self.module_loader = loader.or(module_loader);
                self.module_byte_loader = byte_loader.or(module_byte_loader);
                self.canvas2d = canvas2d_out;
                self.idb = idb_out;
                self.jit = jit;
                self.regex_cache = regex_cache_out;
                self.last_observer_layout_rev = last_observer_layout_rev_out;
                self.has_animation_event_listeners = has_animation_event_listeners_out;
                self.document_ready_state = document_ready_state_out;
                self.pending_navigation = pending_navigation_out;
                if let Some(saved) = saved_out {
                    self.page_modules = saved;
                } else if let Some(saved) = page_modules {
                    self.page_modules = saved;
                }
                result
            }
            Err(error) => {
                self.web_storage_host = web_storage_host;
                self.fetch_host = fetch_host;
                self.pending_fetches = pending_fetches;
                self.console_host = console_host;
                self.dom_host = dom_host;
                self.module_loader = module_loader;
                self.module_byte_loader = module_byte_loader;
                self.canvas2d = canvas2d.unwrap_or_default();
                self.idb = idb.unwrap_or_default();
                self.jit = jit.unwrap_or_default();
                self.regex_cache = regex_cache.unwrap_or_default();
                self.pending_navigation = pending_navigation;
                if let Some(saved) = page_modules {
                    self.page_modules = saved;
                }
                Err(error)
            }
        }
    }

    /// Serialize the live cells and the side state that eval actually uses.
    ///
    /// # Errors
    /// A live cell type is unregistered, or the side blob cannot be encoded.
    pub fn snapshot(&self) -> Result<RealmSnapshot, VmError> {
        let heap = self
            .heap
            .create_snapshot(&self.registry)
            .map_err(|err| VmError::Host(err.to_string()))?;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(SIDE_MAGIC);
        push_u32(&mut bytes, 1);
        let heap_bytes = heap.to_bytes();
        push_bytes(&mut bytes, &heap_bytes)?;
        push_u64(&mut bytes, self.prng);
        push_u32(&mut bytes, u32_len(self.symbols.len())?);
        for symbol in &self.symbols {
            match symbol {
                None => bytes.push(0),
                Some(text) => {
                    bytes.push(1);
                    push_bytes(&mut bytes, text.as_bytes())?;
                }
            }
        }
        push_u32(&mut bytes, u32_len(self.symbol_registry.len())?);
        for (key, id) in &self.symbol_registry {
            push_bytes(&mut bytes, key.as_bytes())?;
            push_u32(&mut bytes, *id);
        }
        for text in &self.regexp_statics.materialized(&self.heap) {
            push_bytes(&mut bytes, text.as_bytes())?;
        }
        push_bytes(&mut bytes, &self.dispatch)?;
        push_u32(&mut bytes, u32_len(self.dispatch_offsets.len())?);
        for offset in &self.dispatch_offsets {
            push_u32(&mut bytes, *offset);
        }
        push_bytes(&mut bytes, &self.program.to_bytes())?;
        // Appended after the v1 body; older images simply end earlier.
        push_u32(&mut bytes, u32_len(self.bigints.len())?);
        for bigint in &self.bigints {
            push_bytes(&mut bytes, bigint.to_signed_decimal().as_bytes())?;
        }
        let buffers = array_buffer_entries(&self.heap)?;
        push_u32(&mut bytes, u32_len(buffers.len())?);
        for (raw, data) in &buffers {
            push_u32(&mut bytes, *raw);
            push_bytes(&mut bytes, data)?;
        }
        Ok(RealmSnapshot { bytes })
    }

    /// Replace this realm with a snapshot from the same cell type.
    ///
    /// # Errors
    /// The image is truncated, the heap restore failed, or the bytecode image is corrupt.
    pub fn restore(&mut self, snapshot: &RealmSnapshot) -> Result<(), VmError> {
        let mut cur = Cursor {
            bytes: &snapshot.bytes,
            index: 0,
        };
        let magic = cur.take(8)?;
        if magic != SIDE_MAGIC {
            return Err(VmError::Host("bad realm snapshot magic".to_owned()));
        }
        let version = cur.u32()?;
        if version != 1 {
            return Err(VmError::Host(format!(
                "unsupported realm snapshot version {version}"
            )));
        }
        let heap_bytes = cur.bytes_owned()?;
        let heap_image =
            HeapSnapshot::from_bytes(&heap_bytes).map_err(|err| VmError::Host(err.to_string()))?;
        let (mut heap, _roots) = GcHeap::restore_snapshot(&heap_image, &self.registry)
            .map_err(|err| VmError::Host(err.to_string()))?;
        let prng = cur.u64()?;
        let symbol_len = cur.u32()?;
        let mut symbols = Vec::new();
        for _ in 0..symbol_len {
            let tag = cur.u8()?;
            if tag == 0 {
                symbols.push(None);
            } else {
                let bytes = cur.bytes_owned()?;
                let text =
                    String::from_utf8(bytes).map_err(|err| VmError::Host(err.to_string()))?;
                symbols.push(Some(text));
            }
        }
        let reg_len = cur.u32()?;
        let mut symbol_registry = Vec::new();
        for _ in 0..reg_len {
            let key_bytes = cur.bytes_owned()?;
            let key = String::from_utf8(key_bytes).map_err(|err| VmError::Host(err.to_string()))?;
            symbol_registry.push((key, cur.u32()?));
        }
        let mut regexp_slots: [String; 14] = std::array::from_fn(|_| String::new());
        for slot in &mut regexp_slots {
            let bytes = cur.bytes_owned()?;
            *slot = String::from_utf8(bytes).map_err(|err| VmError::Host(err.to_string()))?;
        }
        let regexp_statics = RegexpStatics::from_slots(regexp_slots);
        let dispatch = cur.bytes_owned()?;
        let offset_len = cur.u32()?;
        let mut dispatch_offsets = Vec::new();
        for _ in 0..offset_len {
            dispatch_offsets.push(cur.u32()?);
        }
        let program_bytes = cur.bytes_owned()?;
        let program =
            Program::from_bytes(&program_bytes).map_err(|err| VmError::Host(err.to_string()))?;
        let mut bigints = Vec::new();
        if cur.index < cur.bytes.len() {
            let bigint_len = cur.u32()?;
            for _ in 0..bigint_len {
                let text_bytes = cur.bytes_owned()?;
                let text =
                    String::from_utf8(text_bytes).map_err(|err| VmError::Host(err.to_string()))?;
                let value = BigInt::parse_string(&text)
                    .ok_or_else(|| VmError::Host("bad BigInt in realm snapshot".to_owned()))?;
                bigints.push(value);
            }
        }
        let mut buffers = Vec::new();
        if cur.index < cur.bytes.len() {
            let buffer_len = cur.u32()?;
            for _ in 0..buffer_len {
                let raw = cur.u32()?;
                buffers.push((raw, cur.bytes_owned()?));
            }
        }
        if cur.index != cur.bytes.len() {
            return Err(VmError::Host("trailing realm snapshot bytes".to_owned()));
        }
        if let Some(proto) = heap
            .mutate(|mut scope| native::restore_symbol_prototype(&mut scope))
            .map_err(host_gc)?
        {
            heap.register_named_root(native::SYMBOL_PROTO_ROOT, &proto)
                .map_err(host_gc)?;
        }
        if let Some(proto) = heap
            .mutate(|mut scope| native::restore_bigint_prototype(&mut scope))
            .map_err(host_gc)?
        {
            heap.register_named_root(native::BIGINT_PROTO_ROOT, &proto)
                .map_err(host_gc)?;
        }
        if let Some((proto, ctor)) = heap
            .mutate(|mut scope| native::restore_promise_intrinsics(&mut scope))
            .map_err(host_gc)?
        {
            heap.register_named_root("promise.proto", &proto)
                .map_err(host_gc)?;
            heap.register_named_root("promise.ctor", &ctor)
                .map_err(host_gc)?;
        }
        if let Some((proto, ctor)) = heap
            .mutate(|mut scope| native::restore_async_function_intrinsics(&mut scope))
            .map_err(host_gc)?
        {
            heap.register_named_root("async.function.proto", &proto)
                .map_err(host_gc)?;
            heap.register_named_root("async.function.ctor", &ctor)
                .map_err(host_gc)?;
        }
        if let Some(proto) = heap
            .mutate(|mut scope| native::restore_aggregate_error_intrinsics(&mut scope))
            .map_err(host_gc)?
        {
            heap.register_named_root("aggregate.error.proto", &proto)
                .map_err(host_gc)?;
        }
        let buffer_registry = rehydrate_buffers(&mut heap, buffers)?;
        self.heap = heap;
        self.program = program;
        self.symbols = symbols;
        self.symbol_registry = symbol_registry;
        self.bigints = bigints;
        self.regexp_statics = regexp_statics;
        self.prng = prng;
        self.dispatch = dispatch;
        self.dispatch_offsets = dispatch_offsets;
        self.buffer_registry = buffer_registry;
        Ok(())
    }

    /// Nursery collection. The next eval rebuilds object values from updated edges.
    ///
    /// # Errors
    /// The collector rejected the safepoint.
    pub fn collect_minor(&mut self) -> Result<(), VmError> {
        self.heap.collect_minor().map_err(host_gc)?;
        self.release_dead_buffers();
        Ok(())
    }

    /// Full collection. An ephemeron value stays only while its key stays reachable.
    ///
    /// # Errors
    /// The collector rejected a mark or sweep phase.
    pub fn collect_major(&mut self) -> Result<(), VmError> {
        let _stats = self.heap.collect_major().map_err(host_gc)?;
        self.release_dead_buffers();
        Ok(())
    }

    /// Starts the Initial Mark STW pause and launches concurrent SATB marking.
    ///
    /// # Errors
    /// The collector rejected starting a new major cycle.
    pub fn begin_major_collection(&mut self) -> Result<u32, VmError> {
        let epoch = self.heap.begin_major_collection().map_err(host_gc)?;
        self.release_dead_buffers();
        Ok(epoch)
    }

    /// Starts the Initial Mark STW pause for incremental mutator-thread marking
    /// without waking the background SATB worker between synchronous realm turns.
    ///
    /// # Errors
    /// The collector rejected starting a new major cycle.
    pub fn begin_major_collection_incremental(&mut self) -> Result<u32, VmError> {
        let epoch = self
            .heap
            .begin_major_collection_incremental()
            .map_err(host_gc)?;
        self.release_dead_buffers();
        Ok(epoch)
    }

    /// Traces up to `max_cells` queued `!Sync` objects on the mutator thread.
    ///
    /// Returns `(traced_count, has_more_mutator_gray)`.
    ///
    /// # Errors
    /// The collector rejected cooperative tracing.
    pub fn process_main_thread_marking_budget(
        &mut self,
        max_cells: usize,
    ) -> Result<(usize, bool), VmError> {
        self.heap
            .process_main_thread_marking_budget(max_cells)
            .map_err(host_gc)
    }

    /// Waits for the concurrent SATB worker to drain all currently queued `Sync` work.
    pub fn wait_for_concurrent_marking(&self) {
        self.heap.wait_for_concurrent_marking();
    }

    /// Completes the STW Final Remark phase and frees dead external `ArrayBuffer` stores.
    ///
    /// # Errors
    /// No active SATB cycle or collector failure.
    pub fn finish_major_remark(&mut self) -> Result<ae_gc::MajorRemarkStats, VmError> {
        let stats = self.heap.finish_major_remark().map_err(host_gc)?;
        self.release_dead_buffers();
        Ok(stats)
    }

    /// Advances the non-STW lazy sweep by at most `max_cells` dead objects.
    ///
    /// Returns `(finished, stats)`.
    ///
    /// # Errors
    /// Propagates collector sweep errors.
    pub fn sweep_major_step(
        &mut self,
        max_cells: usize,
    ) -> Result<(bool, ae_gc::MajorSweepStats), VmError> {
        let (finished, stats) = self.heap.sweep_major_step(max_cells).map_err(host_gc)?;
        if finished {
            self.release_dead_buffers();
        }
        Ok((finished, stats))
    }

    /// Returns `true` when an eval finished a sweep and left old-space blocks to compact.
    #[must_use]
    pub fn is_compaction_pending(&self) -> bool {
        self.heap.is_compaction_pending()
    }

    /// Compacts the old-space blocks an eval had to leave in place.
    ///
    /// # Errors
    /// Propagates collector errors.
    pub fn compact_old_space(&mut self) -> Result<(), VmError> {
        self.heap.compact_old_space().map(|_| ()).map_err(host_gc)
    }

    /// Returns `true` when a concurrent SATB major cycle is currently active.
    #[must_use]
    pub fn is_marking_active(&self) -> bool {
        self.heap.is_marking_active()
    }

    /// Returns `true` when the concurrent SATB worker has drained all available `Sync` work.
    #[must_use]
    pub fn is_concurrent_marking_idle(&self) -> bool {
        self.heap.is_concurrent_marking_idle()
    }

    /// Returns `true` when Final Remark completed and lazy sweep has remaining dead cells.
    #[must_use]
    pub fn is_major_sweep_pending(&self) -> bool {
        self.heap.is_major_sweep_pending()
    }

    /// Charges embedder-owned external bytes (such as decoded images or canvas pixels)
    /// to this realm's GC heap budget.
    pub const fn set_host_external_bytes(&mut self, bytes: usize) {
        self.heap.set_host_external_bytes(bytes);
    }

    /// Heap usage and collection counts at the last mutator boundary.
    #[must_use]
    pub fn heap_stats(&self) -> ae_gc::GcHeapStats {
        self.heap.stats()
    }

    /// Turns the collector's check of its remembered set, which reads the whole
    /// old space before every scavenge, on or off. Debug builds have it on; a
    /// measurement of what collections cost turns it off.
    pub const fn set_remembered_set_verification(&mut self, enabled: bool) {
        self.heap.set_remembered_set_verification(enabled);
    }

    /// Cells still allocated.
    #[must_use]
    pub fn live_cell_count(&self) -> usize {
        self.heap.stats().live_cells
    }

    /// Live out-of-cage resources. ArrayBuffer backing stores are the only entries today.
    #[must_use]
    pub fn external_handle_count(&self) -> usize {
        self.heap.stats().external_handles
    }

    fn release_dead_buffers(&mut self) {
        let records = self.heap.drain_finalization_registry(self.buffer_registry);
        for record in records {
            // Entries with the high bit set belong to `wasm_api`'s collectable Arena.
            if record.held_value & wasm_api::FINALIZER_TAG != 0 {
                wasm_api::release_dead_entry(record.held_value & !wasm_api::FINALIZER_TAG);
                continue;
            }
            let Ok(raw) = u32::try_from(record.held_value) else {
                continue;
            };
            let _removed = self.heap.remove_external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(raw),
                ExternalTypeTag::BACKING_STORE,
            );
        }
    }
}

fn register_roots(heap: &mut GcHeap, boot: &native::Boot) -> Result<(), VmError> {
    let pairs = [
        ("global", &boot.global),
        ("lexical", &boot.lexical),
        ("object.proto", &boot.object_proto),
        ("function.proto", &boot.function_proto),
        ("async.function.proto", &boot.async_function_proto),
        ("generator.proto", &boot.generator_proto),
        ("iterator.helper.proto", &boot.iterator_helper_proto),
        ("generator.function.proto", &boot.generator_function_proto),
        ("generator.function.ctor", &boot.generator_function_ctor),
        ("iterator.proto", &boot.iterator_proto),
        ("async.generator.proto", &boot.async_generator_proto),
        (
            "async.generator.function.proto",
            &boot.async_generator_function_proto,
        ),
        (
            "async.generator.function.ctor",
            &boot.async_generator_function_ctor,
        ),
        ("async.function.ctor", &boot.async_function_ctor),
        ("array.proto", &boot.array_proto),
        ("string.proto", &boot.string_proto),
        ("number.proto", &boot.number_proto),
        ("boolean.proto", &boot.boolean_proto),
        (native::SYMBOL_PROTO_ROOT, &boot.symbol_proto),
        (native::BIGINT_PROTO_ROOT, &boot.bigint_proto),
        ("error.proto", &boot.error_proto),
        ("type_error.proto", &boot.type_error_proto),
        ("reference_error.proto", &boot.reference_error_proto),
        ("syntax_error.proto", &boot.syntax_error_proto),
        ("range_error.proto", &boot.range_error_proto),
        ("eval_error.proto", &boot.eval_error_proto),
        ("uri_error.proto", &boot.uri_error_proto),
        ("suppressed_error.proto", &boot.suppressed_error_proto),
        ("regexp.proto", &boot.regexp_proto),
        ("iter.proto", &boot.iter_proto),
        ("map.proto", &boot.map_proto),
        ("set.proto", &boot.set_proto),
        ("weak.map.proto", &boot.weak_map_proto),
        ("weak.set.proto", &boot.weak_set_proto),
        ("weak.ref.proto", &boot.weak_ref_proto),
        ("disposable.proto", &boot.disposable_proto),
        ("async.disposable.proto", &boot.async_disposable_proto),
        ("final.reg.proto", &boot.final_reg_proto),
        ("array.buffer.proto", &boot.array_buffer_proto),
        ("shared.array.buffer.proto", &boot.shared_array_buffer_proto),
        ("data.view.proto", &boot.data_view_proto),
        ("promise.proto", &boot.promise_proto),
        ("promise.ctor", &boot.promise_ctor),
        ("error.ctor", &boot.error_ctor),
        ("object.ctor", &boot.object_ctor),
        ("date.proto", &boot.date_proto),
        ("aggregate.error.proto", &boot.aggregate_error_proto),
        ("typed.array.proto", &boot.typed_array_proto),
        (native::WEAK_SYMBOL_KEYS, &boot.symbol_keys),
        (native::URL_PROTO_ROOT, &boot.url_proto),
        (
            native::URL_SEARCH_PARAMS_PROTO_ROOT,
            &boot.url_search_params_proto,
        ),
        (native::URL_BASE_ROOT, &boot.url_base),
        (native::PERF_OBJECT_ROOT, &boot.performance),
        (native::PERF_TIMING_ROOT, &boot.performance_timing),
        (native::PERF_LAST_ERROR_ROOT, &boot.performance_last_error),
        (native::CONSOLE_COUNTERS_ROOT, &boot.console_counters),
        (native::CONSOLE_TIMERS_ROOT, &boot.console_timers),
        (native::TIMER_REGISTRY_ROOT, &boot.timers),
        (native::ANIMATION_FRAME_ROOT, &boot.animation_frames),
    ];
    for (name, root) in pairs {
        heap.register_named_root(name, root).map_err(host_gc)?;
    }
    for element in crate::buffer::ELEMENTS {
        let root = boot
            .typed_protos
            .get(element.kind as usize)
            .ok_or_else(|| VmError::Host("bad typed array prototype".to_owned()))?;
        heap.register_named_root(element.proto_root, root)
            .map_err(host_gc)?;
    }
    Ok(())
}

fn array_buffer_entries(heap: &GcHeap) -> Result<Vec<(u32, Vec<u8>)>, VmError> {
    let mut entries = Vec::new();
    for ptr in heap.cells_of::<JsCell>() {
        let (kind, handle_raw) = {
            let cell = heap.read_cell::<JsCell>(ptr).map_err(host_gc)?;
            (cell.kind(), cell.primitive_id())
        };
        if kind != KIND_ARRAY_BUFFER || handle_raw == 0 {
            continue;
        }
        let bytes = heap
            .external::<crate::buffer::DataBlock>(
                ExternalHandle::from_raw(handle_raw),
                ExternalTypeTag::BACKING_STORE,
            )
            .map_err(host_gc)?
            .to_vec();
        entries.push((ptr.raw(), bytes));
    }
    Ok(entries)
}

fn rehydrate_buffers(
    heap: &mut GcHeap,
    entries: Vec<(u32, Vec<u8>)>,
) -> Result<FinalizationRegistryId, VmError> {
    for ptr in heap.cells_of::<JsCell>() {
        let kind = heap.read_cell::<JsCell>(ptr).map_err(host_gc)?.kind();
        if kind == KIND_ARRAY_BUFFER {
            heap.write_cell(ptr, |cell: &mut JsCell| cell.set_primitive_id(0))
                .map_err(host_gc)?;
        }
    }
    for (raw, bytes) in entries {
        let ptr = CompressedPtr::from_raw(raw);
        let kind = heap.read_cell::<JsCell>(ptr).map_err(host_gc)?.kind();
        if kind != KIND_ARRAY_BUFFER {
            return Err(VmError::Host(
                "snapshot buffer is not an ArrayBuffer".to_owned(),
            ));
        }
        let len = bytes.len();
        let handle = heap
            .insert_external_sized(
                ExternalTypeTag::BACKING_STORE,
                crate::buffer::DataBlock::owned(bytes),
                len,
            )
            .map_err(host_gc)?;
        heap.write_cell(ptr, |cell: &mut JsCell| {
            cell.set_primitive_id(handle.raw());
        })
        .map_err(host_gc)?;
    }
    let mut attached = Vec::new();
    for ptr in heap.cells_of::<JsCell>() {
        let (kind, handle) = {
            let cell = heap.read_cell::<JsCell>(ptr).map_err(host_gc)?;
            (cell.kind(), cell.primitive_id())
        };
        if kind == KIND_ARRAY_BUFFER && handle != 0 {
            attached.push((ptr, handle));
        }
    }
    heap.mutate(|mut scope| {
        let id = scope.create_finalization_registry();
        for (ptr, handle) in attached {
            let cell = scope.handle_from_live::<JsCell>(ptr).map_err(host_gc)?;
            let token = u64::from(handle);
            scope.finalization_register(id, cell.erase(), token, None, Some(token));
        }
        Ok(id)
    })
}

pub(crate) fn link(into: &mut Program, extra: Program) -> Result<u32, VmError> {
    let const_base = u32_len(into.constants.len())?;
    let func_base = u32_len(into.functions.len())?;
    into.constants.extend(extra.constants);
    for mut func in extra.functions {
        rebase(&mut func, const_base, func_base).map_err(|err| VmError::Host(err.to_string()))?;
        into.functions.push(func);
    }
    func_base
        .checked_add(extra.main)
        .ok_or_else(|| VmError::Host("function index overflow".to_owned()))
}

fn host_gc(err: GcError) -> VmError {
    // Temporary diagnosis aid: capture where the failing cell access happens.
    let trace = std::backtrace::Backtrace::force_capture();
    VmError::Host(format!("{err}\n{trace}"))
}

fn u32_len(len: usize) -> Result<u32, VmError> {
    u32::try_from(len).map_err(|_| VmError::Host("length exceeds u32".to_owned()))
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), VmError> {
    push_u32(out, u32_len(bytes.len())?);
    out.extend_from_slice(bytes);
    Ok(())
}

struct Cursor<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], VmError> {
        let end = self
            .index
            .checked_add(len)
            .ok_or_else(|| VmError::Host("snapshot overflow".to_owned()))?;
        let slice = self
            .bytes
            .get(self.index..end)
            .ok_or_else(|| VmError::Host("truncated realm snapshot".to_owned()))?;
        self.index = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, VmError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, VmError> {
        let bytes = self.take(4)?;
        let array = [bytes[0], bytes[1], bytes[2], bytes[3]];
        Ok(u32::from_le_bytes(array))
    }

    fn u64(&mut self) -> Result<u64, VmError> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    fn bytes_owned(&mut self) -> Result<Vec<u8>, VmError> {
        let len = value::u32_as_usize(self.u32()?);
        Ok(self.take(len)?.to_vec())
    }
}

/// NaN-box bits plus the only object capability.
///
/// This is one tagged slot of the canonical frame image ([`crate::frame`]):
/// `bits` at [`crate::frame::BITS_OFFSET`] and the capability at
/// [`crate::frame::CAPABILITY_OFFSET`]. The bits are a cache of the capability;
/// a frame reconstructed after a move calls [`Val::from_cell`] to rebuild them.
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct Val<'gc> {
    bits: u64,
    cell: Option<Gc<'gc, JsCell>>,
}

impl<'gc> Val<'gc> {
    /// The heap cell behind this value, when it is an object at all — the
    /// accessor exists for sibling modules outside the `exec` tree, which the
    /// private field itself is closed to.
    pub(crate) fn cell(self) -> Option<Gc<'gc, JsCell>> {
        self.cell
    }
    /// The raw immediate bits — the identity primitive values compare by when
    /// associating parse-time metadata with a possibly-replaced slot.
    pub(crate) fn raw_bits(self) -> u64 {
        self.bits
    }
    pub(crate) fn undef() -> Self {
        Self {
            bits: value::undef(),
            cell: None,
        }
    }

    pub(crate) fn null() -> Self {
        Self {
            bits: value::null(),
            cell: None,
        }
    }

    pub(crate) fn bool(bit: bool) -> Self {
        Self {
            bits: value::bool_bits(bit),
            cell: None,
        }
    }

    pub(crate) fn number(number: f64) -> Self {
        Self {
            bits: number_bits(number),
            cell: None,
        }
    }

    pub(crate) fn symbol(id: u32) -> Self {
        Self {
            bits: value::symbol_bits(id),
            cell: None,
        }
    }

    pub(crate) fn bigint(id: u32) -> Self {
        Self {
            bits: value::bigint_bits(id),
            cell: None,
        }
    }

    pub(crate) fn from_cell(cell: Gc<'gc, JsCell>) -> Self {
        Self::from_parts(value::heap_bits(cell.compressed().raw()), Some(cell))
    }

    /// Rebuilds a value from a frame word and its GC capability.
    ///
    /// The capability is authoritative for identity and liveness; `bits` is
    /// its cached NaN-box spelling. [`crate::frame::Registers`] refreshes the
    /// cache from the capability at a safepoint.
    pub(crate) fn from_parts(bits: u64, cell: Option<Gc<'gc, JsCell>>) -> Self {
        Self { bits, cell }
    }

    /// Both values are the same heap object.
    pub(crate) fn same_object(self, other: Self) -> bool {
        match (self.cell, other.cell) {
            (Some(left), Some(right)) => left.compressed().raw() == right.compressed().raw(),
            _ => false,
        }
    }

    fn bits(bits: u64) -> Self {
        Self::from_parts(bits, None)
    }
}

fn number_bits(number: f64) -> u64 {
    if let Some(integer) = exact_i32(number) {
        value::int_bits(integer)
    } else {
        value::float_bits(number)
    }
}

fn exact_i32(number: f64) -> Option<i32> {
    if !number.is_finite() || number == 0.0 || number.fract() != 0.0 {
        return None;
    }
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&number) {
        return None;
    }
    let integer = value::to_int32(number);
    if f64::from(integer) == number {
        Some(integer)
    } else {
        None
    }
}

/// Thrown value or a host failure. Script text never panics.
pub(crate) enum Fail<'gc> {
    Throw(Val<'gc>),
    Host(String),
}

pub(crate) fn host<'gc>(message: impl Into<String>) -> Fail<'gc> {
    Fail::Host(message.into())
}

/// Ordinary call. Method and `new` are opcode modes, not this enum.
pub(crate) enum CallMode {
    Call,
}

/// Own property attributes exposed to the Object builtins.
pub(crate) struct OwnProperty<'gc> {
    pub(crate) value: Val<'gc>,
    pub(crate) getter: Option<Val<'gc>>,
    pub(crate) setter: Option<Val<'gc>>,
    pub(crate) writable: bool,
    pub(crate) enumerable: bool,
    pub(crate) configurable: bool,
    pub(crate) accessor: bool,
}

/// Sparse property descriptor used by `ToPropertyDescriptor` and
/// `[[DefineOwnProperty]]`. `None` means the field is absent, not `undefined`.
///
/// Spec: ECMA-262 §6.2.6.
#[derive(Clone, Copy)]
pub(crate) struct PropertyDesc<'gc> {
    /// Optional `[[Value]]`.
    pub(crate) value: Option<Val<'gc>>,
    /// Optional `[[Writable]]`.
    pub(crate) writable: Option<bool>,
    /// Optional `[[Getter]]`.
    pub(crate) getter: Option<Val<'gc>>,
    /// Optional `[[Setter]]`.
    pub(crate) setter: Option<Val<'gc>>,
    /// Optional `[[Enumerable]]`.
    pub(crate) enumerable: Option<bool>,
    /// Optional `[[Configurable]]`.
    pub(crate) configurable: Option<bool>,
}

impl<'gc> PropertyDesc<'gc> {
    pub(crate) fn empty() -> Self {
        Self {
            value: None,
            writable: None,
            getter: None,
            setter: None,
            enumerable: None,
            configurable: None,
        }
    }

    pub(crate) fn data_value(value: Val<'gc>) -> Self {
        let mut desc = Self::empty();
        desc.value = Some(value);
        desc
    }

    pub(crate) fn has_any(self) -> bool {
        self.value.is_some()
            || self.writable.is_some()
            || self.getter.is_some()
            || self.setter.is_some()
            || self.enumerable.is_some()
            || self.configurable.is_some()
    }

    pub(crate) fn is_accessor(self) -> bool {
        self.getter.is_some() || self.setter.is_some()
    }

    pub(crate) fn is_data(self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    pub(crate) fn is_generic(self) -> bool {
        !self.is_accessor() && !self.is_data()
    }
}

/// One regexp match. `groups` are captures after the full match, in exact
/// UTF-16 code units — a capture may hold an unpaired surrogate, which a
/// `String` could only spell lossily (ECMA-262 §6.1.4).
pub(crate) struct ReMatch {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<Vec<u16>>>,
    /// Named captures as (1-based group index, canonical name) pairs in
    /// capture-opening order — empty when the pattern declares no names.
    /// Duplicate names keep one entry per group (they are legal in disjoint
    /// alternatives), so the result's `groups` object collapses them by name.
    pub names: Vec<(u16, String)>,
    /// Capture spans parallel to `groups` but INCLUDING group 0 at slot 0 —
    /// the `/d` result shape reads start/end positions directly.
    pub spans: Vec<Option<(usize, usize)>>,
}

pub(crate) enum Hint {
    Default,
    Number,
    String,
}

/// Matches the exact shape the compiler emits for private elements:
/// `\u{0}#name#<decimal counter>` (see `private_key` in ae-js-bytecode).
/// Bare NUL-prefixed user keys — legal property names — must not trip the
/// brand check, so the trailing counter is verified as decimal digits.
pub(crate) fn compiled_private_key(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('\0') else {
        return false;
    };
    let Some((_, tail)) = rest.rsplit_once('#') else {
        return false;
    };
    !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum PKey {
    Index(u32),
    Str(Name),
    Sym(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Trying,
    InCatch,
    InFinally,
}

enum Pending<'gc> {
    None,
    Normal,
    Throw(Val<'gc>),
    Return(Val<'gc>),
    Unwind { depth: u32, pc: u32 },
}

struct TryRec {
    /// Program counter of the `Try` instruction that opened the region. A
    /// jump landing at or before it leaves the region even when the
    /// environment depth matches (a loop head before the `try`).
    start_pc: u32,
    catch_pc: u32,
    finally_pc: u32,
    end_pc: u32,
    env_len: usize,
    /// Shared argument-stack and mark depths at the `Try` instruction. An
    /// abrupt completion inside the region can strike between `ArgMark` and
    /// the call that drains it, so entering the catch or finally handler
    /// restores both depths — otherwise the leaked values surface as extra
    /// leading arguments of the next call's `take_args`.
    arg_len: usize,
    mark_len: usize,
    phase: Phase,
}

struct TryView {
    start_pc: u32,
    catch_pc: u32,
    finally_pc: u32,
    end_pc: u32,
    env_len: usize,
    arg_len: usize,
    mark_len: usize,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum VariableEnv<'gc> {
    /// The global environment's object record plus the root declarative record.
    Global,
    /// A declarative/function environment that owns `var` bindings for this frame.
    Declarative(Gc<'gc, JsCell>),
}

/// One activation of a bytecode function.
///
/// This is the canonical frame for every execution tier ([`crate::frame`]).
/// `regs` is the same register file a compiled baseline leaf addresses; the
/// remaining fields are host-side state that compiled code cannot observe yet.
struct Frame<'gc> {
    func: u32,
    pc: usize,
    /// Bytecode registers, in slot order. This is the canonical frame image:
    /// slot `i` is register `i`, and compiled code reads it at
    /// [`crate::frame::TAGGED_SLOT_BYTES`]-wide offsets from the image base.
    regs: crate::frame::Registers<'gc>,
    env_base: usize,
    entry_envs: usize,
    this_bits: u64,
    /// A direct receiver unless `this_uninit` is set. Before super(), the
    /// first arrow capture installs a shared environment here. Its traced
    /// receiver field is filled by BindThisValue, including after suspension.
    this_cell: Option<Gc<'gc, JsCell>>,
    this_uninit: bool,
    new_target: Val<'gc>,
    callee: Val<'gc>,
    captured_env: Option<Gc<'gc, JsCell>>,
    first_env_done: bool,
    return_dst: u32,
    tries: Vec<TryRec>,
    pending: Pending<'gc>,
    completion: Val<'gc>,
    strict: bool,
    derived: bool,
    constructing: bool,
    args: Vec<Val<'gc>>,
    /// Variable environment used by direct/indirect eval declaration instantiation
    /// (ECMA-262 §19.2.1.1). Ordinary functions update this when their first
    /// function environment is entered.
    var_env: VariableEnv<'gc>,
    /// Still executing the parameter-binding prologue of a function with
    /// non-simple formals. The parameter environment is the variable
    /// environment until the body environment is entered, so a direct eval
    /// here must treat the current environment itself as an intervening
    /// scope (ECMA-262 §19.2.1.4 step 3.b with §10.2.11 steps 19–22).
    param_phase: bool,
    /// True only for an eval script execution frame.
    eval_frame: bool,
    /// Eval frame created by the test262 `$262.evalScript` host hook, which
    /// evaluates as a classic script: unlike eval code, its global bindings
    /// are non-configurable (ECMA-262 §16.1.7 vs §19.2.1.1).
    classic_script: bool,
    /// Frame that owns the function `this` binding for direct eval. Eval has no
    /// function environment of its own; `this` and derived-constructor initialization
    /// delegate to the calling frame (ECMA-262 §9.1.1.3, §19.2.1.1).
    this_owner: Option<usize>,
    /// Whether the current source is inside a function for `new.target` eval rules.
    in_function: bool,
    /// Whether the current function environment has a super-property binding.
    super_property: bool,
    /// Whether the current function environment is a derived constructor.
    super_call: bool,
    async_promise: Option<Gc<'gc, JsCell>>,
    /// Generator object owning this frame while it executes a generator body
    /// (ECMA-262 §27.3.1). Return/throw crossing the frame boundary completes
    /// the generator instead of propagating into the resumer's register file.
    generator: Option<Gc<'gc, JsCell>>,
    async_suspended: bool,
    arg_base: usize,
    mark_base: usize,
    /// `native_callees.len()` when this frame was pushed. A longer list means
    /// a builtin is the running context; an equal list means this frame is.
    native_depth: usize,
    /// `Interp::live_slots` when this frame was pushed, which lets the total
    /// be bounded without walking the stack.
    slots_below: usize,
}

struct Meta {
    length: u32,
    registers: u32,
    strict: bool,
    arrow: bool,
    /// The body may evaluate `new.target`, and eval code it contains inherits
    /// that capability (ECMA-262 §19.2.1.1 step 11.5).
    new_target: bool,
    derived: bool,
    class_ctor: bool,
    construct: bool,
    script: bool,
    is_async: bool,
    is_generator: bool,
    no_arguments: bool,
    non_simple_params: bool,
}

/// Per-module state for Cyclic Module evaluation (ECMA-262 §16.2.1.6).
///
/// `order` is unset until the module is async or depends on an async module.
/// `done` is [[AsyncEvaluationOrder]] `done`. The body's result promise is
/// `body`; the host reads that value. The cycle-root evaluation promise from
/// `Evaluate` is not reified here: this host drains the graph to completion.
pub(crate) struct ModuleProgress<'gc> {
    pub(crate) status: u8,
    pub(crate) dfs_ancestor: u32,
    pub(crate) pending: u32,
    pub(crate) cycle_root: u32,
    pub(crate) parents: Vec<u32>,
    pub(crate) order: Option<u32>,
    pub(crate) done: bool,
    pub(crate) has_tla: bool,
    pub(crate) body: Option<Gc<'gc, JsCell>>,
    pub(crate) error: Option<Val<'gc>>,
}

/// One ECMA-262 promise job queued for the realm microtask checkpoint.
pub(crate) enum Microtask<'gc> {
    /// `NewPromiseReactionJob` closure state (ECMA-262 §27.2.2.1).
    Reaction {
        handler: Val<'gc>,
        capability: Gc<'gc, JsCell>,
        rejection: bool,
        argument: Val<'gc>,
    },
    /// `NewPromiseResolveThenableJob` closure state (ECMA-262 §27.2.2.2).
    Thenable {
        promise: Gc<'gc, JsCell>,
        thenable: Val<'gc>,
        then: Val<'gc>,
    },
    /// Notify every `MutationObserver` with queued records (WHATWG DOM §4.3,
    /// queue a mutation observer microtask). `Interp::dom_host_call` enqueues
    /// one when a DOM operation runs and the realm has observers.
    MutationObservers,
    /// Deliver pending `ResizeObserver` and `IntersectionObserver` observations
    /// (Resize Observer 1 §3.3, Intersection Observer §3.2).
    LayoutObservers,
    /// Host load of a dynamic `import()` (ECMA-262 §13.3.10).
    DynamicImport {
        /// Promise returned to the caller.
        promise: Gc<'gc, JsCell>,
        /// Script path or module id the specifier resolves against.
        referrer: String,
        /// Specifier text after `ToString`.
        specifier: String,
        /// `0` evaluates, `1` is `import.source`, `2` is `import.defer`.
        phase: u8,
        /// Module type selected by the request's `type` attribute.
        kind: crate::module_rec::ModuleType,
    },
    /// A `queueMicrotask` callback awaiting the next checkpoint (WHATWG HTML
    /// §8.1.5.3). It joins the same FIFO as the ECMA-262 §27.2 promise jobs.
    Callback {
        /// The callback to invoke with no arguments.
        callback: Val<'gc>,
    },
}

/// Mutable interpreter state for one mutation epoch.
pub(crate) struct Interp<'gc> {
    pub(crate) scope: GcScope<'gc>,
    program: std::rc::Rc<Program>,
    /// Primitive string cells for constant-pool entries, allocated once per
    /// interpreter epoch (per timer/script task) instead of on every
    /// `LoadConst` execution. Primitive strings are immutable values, so
    /// sharing the cell is observationally identical; the vector is rewritten
    /// in place at every moving-GC safepoint like the other interpreter roots.
    pub(crate) const_strings: Vec<Option<Val<'gc>>>,
    symbols: Vec<Option<String>>,
    symbol_registry: Vec<(String, u32)>,
    bigints: Vec<BigInt>,
    regexp_statics: RegexpStatics,
    /// Compiled patterns reused by `exec`/`test` (ECMA-262 §22.2.7.2).
    regex_cache: crate::regex_cache::RegexCache,
    prng: u64,
    pub(crate) global: Gc<'gc, JsCell>,
    lexical: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    async_function_proto: Gc<'gc, JsCell>,
    pub(crate) generator_proto: Gc<'gc, JsCell>,
    pub(crate) iterator_helper_proto: Gc<'gc, JsCell>,
    pub(crate) generator_function_proto: Gc<'gc, JsCell>,
    pub(crate) async_generator_proto: Gc<'gc, JsCell>,
    pub(crate) async_generator_function_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    number_proto: Gc<'gc, JsCell>,
    boolean_proto: Gc<'gc, JsCell>,
    symbol_proto: Gc<'gc, JsCell>,
    bigint_proto: Gc<'gc, JsCell>,
    map_proto: Gc<'gc, JsCell>,
    set_proto: Gc<'gc, JsCell>,
    weak_map_proto: Gc<'gc, JsCell>,
    weak_set_proto: Gc<'gc, JsCell>,
    weak_ref_proto: Gc<'gc, JsCell>,
    disposable_proto: Gc<'gc, JsCell>,
    async_disposable_proto: Gc<'gc, JsCell>,
    final_reg_proto: Gc<'gc, JsCell>,
    array_buffer_proto: Gc<'gc, JsCell>,
    shared_array_buffer_proto: Gc<'gc, JsCell>,
    data_view_proto: Gc<'gc, JsCell>,
    promise_proto: Gc<'gc, JsCell>,
    promise_ctor: Gc<'gc, JsCell>,
    pub(crate) date_proto: Gc<'gc, JsCell>,
    /// Set only for the span of a single generator `next` drive: the
    /// delegated iterator's result object passes through to the consumer
    /// verbatim, so its `value` reads stay lazy exactly as YieldDelegate
    /// specifies. The object itself roots in the cell's promise_result.
    pub(crate) delegate_forward: bool,
    /// Whether the active delegation iterates a true async iterator — its
    /// values pass through unwrapped, unlike async-from-sync delegation
    /// where each value awaits (ECMA-262 §27.6.3.6 step 5).
    pub(crate) delegate_async: bool,
    aggregate_error_proto: Gc<'gc, JsCell>,
    typed_protos: [Gc<'gc, JsCell>; 12],
    buffer_registry: ae_gc::FinalizationRegistryId,
    pub(crate) error_proto: Gc<'gc, JsCell>,
    pub(crate) type_error_proto: Gc<'gc, JsCell>,
    pub(crate) reference_error_proto: Gc<'gc, JsCell>,
    pub(crate) syntax_error_proto: Gc<'gc, JsCell>,
    pub(crate) range_error_proto: Gc<'gc, JsCell>,
    pub(crate) eval_error_proto: Gc<'gc, JsCell>,
    pub(crate) uri_error_proto: Gc<'gc, JsCell>,
    /// Installed once at boot and deliberately outside the realm-swap slot
    /// set: the positional realm machinery prices an eleventh canonical
    /// intrinsic across five coordinated sites, while the only cost of a
    /// stable main-realm prototype is mis-prototyping a SuppressedError
    /// constructed inside a child-realm eval.
    pub(crate) suppressed_error_proto: Gc<'gc, JsCell>,
    regexp_proto: Gc<'gc, JsCell>,
    iter_proto: Gc<'gc, JsCell>,
    frames: Vec<Frame<'gc>>,
    envs: Vec<Gc<'gc, JsCell>>,
    arg_stack: Vec<Val<'gc>>,
    slot_pool: crate::frame::SlotPool<'gc>,
    /// Reused by [`Interp::safepoint_collect`]; empty between collections.
    safepoint_roots: Vec<ae_gc::cage::CompressedPtr>,
    marks: Vec<usize>,
    /// Callee cells of in-flight native calls, innermost last. Natives run
    /// without bytecode frames, so error branding reads the active builtin's
    /// realm capture from here (ECMA-262 §9.3.1).
    pub(crate) native_callees: Vec<Gc<'gc, JsCell>>,
    /// Native and generator locals held across callbacks and safepoints.
    /// The collector rewrites these cells in place when moving them.
    pub(crate) resume_pins: Vec<Gc<'gc, JsCell>>,
    exception: Option<Val<'gc>>,
    returned: Option<Val<'gc>>,
    throw_floor: usize,
    closed_iters: Vec<u32>,
    debugger_hits: u32,
    microtasks: VecDeque<Microtask<'gc>>,
    /// The realm's clock for `performance.now()`/`timeOrigin`. Rebuilt from
    /// the owning [`Realm`] on every eval; the source is shared, not restarted.
    pub(crate) performance: perf_api::PerformanceClock,
    pub(crate) canvas2d: std::collections::BTreeMap<u64, canvas2d::Canvas2dState>,
    pub(crate) idb: indexeddb::IdbState,
    /// Event-loop tasks page script has queued in this epoch.
    pub(crate) script_tasks: u64,
    /// Listener exceptions seen in this epoch.
    pub(crate) listener_errors: u64,
    pub(crate) web_storage_host: Option<Box<dyn WebStorageHost>>,
    pub(crate) fetch_host: Option<Box<dyn FetchHost>>,
    pub(crate) pending_fetches: fetch_api::PendingFetches,
    /// The embedder console sink for the active evaluation.
    pub(crate) console_host: Option<Box<dyn ConsoleHost>>,
    /// The embedder document for `document` and DOM wrappers. `None` means the
    /// globals are not installed.
    pub(crate) dom_host: Option<Box<dyn DomHost>>,
    /// `NodeIterator`s whose filter callback is currently running, innermost
    /// last. Pinned strongly so GC cannot collect an in-flight iterator.
    pub(crate) dom_active_traversers: Vec<Gc<'gc, JsCell>>,
    /// Every live `NodeIterator` created in this realm, held weakly so ordinary
    /// DOM removals outside `acceptNode()` also run the §6.1 pre-remove steps.
    pub(crate) dom_live_node_iterators: Vec<ae_gc::weak::WeakRef<JsCell>>,
    /// Root node handles of tree mutations awaiting the custom element
    /// reaction pass. Nested lifecycle-callback mutations append here and the
    /// outer pass drains them on its next round.
    pub(crate) ce_pending_roots: Vec<u64>,
    pub(crate) module_loader: Option<ModuleSourceLoader>,
    pub(crate) module_byte_loader: Option<crate::module_rec::ModuleBytesLoader>,
    pub(crate) script_referrer: String,
    /// Document import map used for static/dynamic module resolution (WHATWG HTML §8.1.6.5).
    pub(crate) import_map: crate::import_map::ImportMap,
    /// Environment parent shared by module environments.
    pub(crate) module_parent: Option<Gc<'gc, JsCell>>,
    /// Dynamic `import()` promises waiting for a module to finish evaluating.
    /// `(watch, promise, phase, result module)`.
    pub(crate) module_import_waiters: Vec<(usize, Gc<'gc, JsCell>, u8, usize)>,
    /// When set, the outermost frame returns before executing this pc.
    /// Module instantiation runs the declaration prefix, then evaluation
    /// resumes at the same pc.
    pub(crate) prefix_stop: Option<u32>,
    /// Loop-OSR counters, compiled loops, and report for this epoch.
    pub(crate) jit: jit::JitState,
    /// Measured native/interpreted script execution for the active epoch.
    pub(crate) script_telemetry: jit::ScriptTelemetry,
    /// Module code's `this` binding is `undefined` (ECMA-262 §10.4.1).
    pub(crate) module_this: bool,
    /// Prepared module graph for the active evaluation. Empty outside it.
    pub(crate) module_graph: Vec<crate::module_rec::PreparedModule>,
    /// Module environments parallel to [`Self::module_graph`].
    pub(crate) module_envs: Vec<Gc<'gc, JsCell>>,
    /// Linked function index of each module.
    pub(crate) module_mains: Vec<u32>,
    /// Evaluation pc of each module.
    pub(crate) module_eval_pcs: Vec<u32>,
    /// Cyclic-module evaluation state, parallel to [`Self::module_graph`].
    pub(crate) module_progress: Vec<ModuleProgress<'gc>>,
    /// Next [[AsyncEvaluationOrder]] integer for this graph.
    pub(crate) module_async_counter: u32,
    /// Graph entry whose completion the host reports.
    pub(crate) module_entry: usize,
    /// Sync completion of the entry, captured before a later module overwrites
    /// [`Self::returned`].
    pub(crate) module_entry_completion: Option<Val<'gc>>,
    pub(crate) code_policy: CodePolicy,
    /// Remaining bytecode instruction budget. `u64::MAX` is effectively
    /// unlimited for production use; conformance harnesses set a finite
    /// budget so a pathological or non-terminating program unwinds with a
    /// host error instead of consuming a worker forever.
    pub(crate) fuel: u64,
    /// Shared host-settable interrupt flag checked at loop back-edges, call
    /// entry, and native iteration loops.
    pub(crate) interrupt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Counter throttling `eval_deadline` clock reads to once per 4,096 checks.
    pub(crate) deadline_tick: u16,
    /// The heap's [`ae_gc::GcHeap::relocation_epoch`], refreshed after every
    /// safepoint. Object-address caches (such as `Map`/`Set` object-key hash
    /// buckets) are rebuilt lazily when it has moved on.
    pub(crate) gc_epoch: u64,
    /// Optional cooperative wall-clock deadline checked between independent
    /// macrotasks and animation-frame callbacks.
    pub(crate) task_deadline: Option<std::time::Instant>,
    /// Optional hard wall-clock deadline checked periodically in `charge_step`.
    pub(crate) eval_deadline: Option<std::time::Instant>,
    /// Last `DomHost::layout_revision()` at which layout observers were
    /// evaluated.
    pub(crate) last_observer_layout_rev: Option<u64>,
    pub(crate) has_animation_event_listeners: bool,
    pub(crate) document_ready_state: &'static str,
    pub(crate) allow_cross_origin_navigation: bool,
    pub(crate) pending_navigation: Option<crate::PendingLocationNavigation>,
    /// Single-entry epoch-keyed cache for live `HTMLCollection`/`NodeList`
    /// host queries so indexed loops (`for (i = 0; i < els.length; i++) els[i]`)
    /// stay O(N) instead of O(N²) while remaining 100% live across any DOM
    /// mutation (`epoch == 0` disables caching for stateless test hosts).
    pub(crate) dom_collection_cache: Option<(u64, u64, u32, String, String, Vec<u64>)>,
    /// Current timer nesting level (WHATWG HTML §8.6.1 step 10). Zero outside
    /// timer callbacks; incremented for timers scheduled inside a callback so
    /// nesting > 5 clamps delays < 4 ms to 4 ms (step 11).
    pub(crate) timer_nesting: u32,
}

mod abort;
mod animation_frame;
pub(crate) mod canvas2d;
pub(crate) mod collections_extra;
mod console;
pub(crate) mod css_style;
pub(crate) mod cssom;
mod custom_elements;
pub(crate) mod data_transfer;
pub(crate) mod dialog;
pub(crate) mod document_extra;
mod dom;
mod dom_attr;
mod dom_collections;
mod dom_event;
mod dom_events_options;
mod dom_events_target;
mod dom_exception;
mod dom_fonts;
mod dom_nodes_attr;
mod dom_nodes_equality;
pub(crate) mod dom_nodes_interfaces;
mod dom_nodes_namespaces;
pub(crate) mod dom_parser;
mod dom_range;
mod dom_range_data;
mod dom_traversal_filter;
mod dom_traversal_node_iterator;
#[cfg(test)]
mod dom_traversal_test_host;
mod dom_traversal_tree_walker;
pub(crate) mod element_extra;
pub(crate) mod event_handlers;
pub(crate) mod events;
mod exec_eval;
mod exec_run;
pub(crate) mod fetch_api;
mod forms_api;
pub(crate) mod forms_extra;
pub(crate) mod hit_test;
pub(crate) mod html_stream;
pub(crate) mod marquee;
pub(crate) mod media_extra;
pub(crate) mod messaging;
pub(crate) mod misc_extra;
mod mutation_observer;
pub(crate) mod navigation;
pub(crate) mod navigator_extra;
pub(crate) mod observers;
pub(crate) mod origin;
pub(crate) mod perf_api;
mod promise;
mod safepoint;
pub(crate) mod window_extra;
pub(crate) use safepoint::{NativeCell, NativeRoot};
pub(crate) mod html_globals;
pub(crate) mod indexeddb;
mod selection;
mod shadow;
pub(crate) mod streams_blob;
pub(crate) mod streams_writable;
mod structured_clone;
mod subtle_agree;
pub(crate) mod subtle_crypto;
pub(crate) mod tables;
pub(crate) mod text_codec;
pub(crate) mod timers;
pub(crate) mod validation;
pub(crate) mod wasm_api;
pub(crate) mod web_animation;
pub(crate) mod web_platform;
mod web_storage;
pub(crate) mod web_url;
mod window_event;
pub(crate) mod xhr;
pub(crate) mod xpath;
pub(crate) mod xslt;

pub(crate) use animation_frame::install as install_animation_frames;
pub use console::{ConsoleHost, ConsoleLevel, ConsoleRecord};
pub(crate) use dom::DomConstructor;
pub use dom_event::HostMouseEvent;
pub(crate) use exec_run::{fail_gc, write_slot};
pub use fetch_api::{
    FetchEvent, FetchHost, FetchId, HostFetchHead, HostFetchRequest, HostFetchResponse,
    ResponseType,
};
pub(crate) use promise::CombinatorKind;
pub use timers::TimerOutcome;
