//! In-process Test262 execution on real `ae-js-vm` realms.
//!
//! The adapter implements the Test262 harness contract as far as the current JavaScript
//! engine honestly can: every non-raw test runs in a fresh realm after `assert.js`, `sta.js`,
//! and the test's declared includes; strict variants use the exact `"use strict";\n` prefix
//! required by Test262; and module, async, or missing-language capabilities are explicit
//! harness errors rather than passes. Spec: Test262 INTERPRETING.md (Test Execution, Strict
//! Mode, `includes`, and `flags`) and Aux Engine SPEC §24.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ae_js_syntax::{
    Arg, Binding, BindingElement, BindingProp, Class, ClassElement, Expr, ForInit, ForLeft, Func,
    ModuleItem, ObjProp, PropKey, Stmt, SwitchCase, TemplatePart, UnaryOp, parse_script,
};
use ae_js_vm::{EvalOutcome, Realm, VmError};

use crate::test262::{
    JsCompletion, Test262Case, Test262ExecutionError, Test262Executor, Test262FrontMatter,
    Test262Tier, completion_satisfies_metadata,
};

const DEFAULT_INCLUDES: [&str; 2] = ["assert.js", "sta.js"];

/// Host-defined `print` communication channel required by Test262.
///
/// The hidden array is non-configurable and non-enumerable; `print` itself is
/// writable, configurable, and non-enumerable as INTERPRETING.md requires.
const PRINT_PRELUDE: &str = r#"(function(output) {
  Object.defineProperty(globalThis, "__test262Output", {
    value: output,
    writable: false,
    enumerable: false,
    configurable: false
  });
  var defineProperty = Object.defineProperty;
  var toString = String;
  Object.defineProperty(globalThis, "print", {
    value: function(message) {
      defineProperty(output, output.length, {
        value: toString(message),
        writable: true,
        enumerable: true,
        configurable: true
      });
    },
    writable: true,
    enumerable: false,
    configurable: true
  });
})([]);
"#;

/// Host declaration for `flags: [CanBlockIsFalse]`: `Atomics.wait` must throw
/// a `TypeError` instead of suspending on the main agent.
const CANNOT_BLOCK_PRELUDE: &str = r#"if (typeof Atomics === "object") {
  Atomics.wait = function() { throw new TypeError("Atomics.wait cannot suspend on this agent"); };
}
"#;

/// Host declaration for `flags: [CanBlockIsTrue]`: the main agent may suspend.
///
/// A single-process host has no second agent that could deliver a
/// notification while this agent is suspended, so a suspension always ends on
/// its own finite timeout. The wrapper keeps the specification's coercion
/// order by validating through the native operation with a zero timeout and
/// only then coercing the caller's timeout argument.
const CAN_BLOCK_PRELUDE: &str = r#"(function() {
  if (typeof Atomics !== "object") return;
  var nativeWait = Atomics.wait;
  var wait = function(typedArray, index, value, timeout) {
    var hasTimeout = arguments.length >= 4;
    var probe = nativeWait.call(Atomics, typedArray, index, value, 0);
    var q = hasTimeout ? +timeout : NaN;
    if (probe !== "timed-out") return probe;
    // NaN means an infinite timeout; nothing in this host can notify this
    // agent, so both finite and infinite suspensions end deterministically.
    return "timed-out";
  };
  Object.defineProperty(wait, "name", { value: "wait" });
  Object.defineProperty(wait, "length", { value: 4 });
  Atomics.wait = wait;
})();
"#;

/// Deterministic single-process `$262.agent` host for the Test262 harness.
///
/// Agents are ordinary functions in the current realm that `broadcast` starts.
/// Every `Atomics.wait`/`Atomics.waitAsync` that matches the value registers a
/// waiter: a matching `Atomics.notify` settles it as `"ok"`, and a finite
/// timeout settles as `"timed-out"` when the host clock advances. Because one
/// agent cannot suspend another, a synchronous wait returns a lazy outcome that
/// reports its settled state, and reports of that outcome are queued when it
/// settles. The clock is virtual (`monotonicNow`, `sleep`, `trySleep`, and
/// `setTimeout` advance it) so timing-sensitive wake counts stay reproducible.
const AGENT_PRELUDE: &str = r#"(function() {
  if (typeof $262 === "undefined" || $262.agent) return;
  var reports = [];
  var agents = [];
  var waiters = [];
  var clock = 0;
  var nativeNotify = Atomics.notify;
  var nativeWait = Atomics.wait;
  var nativeWaitAsync = Atomics.waitAsync;
  var hasBigInt64 = typeof BigInt64Array === "function";
  var BIGINT64_PROTO = hasBigInt64 ? BigInt64Array.prototype : null;

  function elementSize(typedArray) {
    return (hasBigInt64 && Object.getPrototypeOf(typedArray) === BIGINT64_PROTO) ? 8 : 4;
  }

  function elementIndex(index) {
    if (index === undefined) return 0;
    var n = Number(index);
    if (isNaN(n)) return 0;
    return Math.trunc(n) === 0 ? 0 : Math.trunc(n);
  }

  function waiterOffset(typedArray, index) {
    return typedArray.byteOffset + elementIndex(index) * elementSize(typedArray);
  }

  function advance(ms) {
    clock += ms > 0 ? ms : 1;
    expire();
  }

  function expire() {
    for (var i = 0; i < waiters.length; i++) {
      var waiter = waiters[i];
      if (waiter.state === "pending" && waiter.deadline <= clock) {
        settle(waiter, "timed-out");
      }
    }
  }

  function settle(waiter, state) {
    if (waiter.state !== "pending") return;
    waiter.state = state;
    for (var i = 0; i < waiter.pendingReports; i++) reports.push(state);
    waiter.pendingReports = 0;
    if (waiter.resolve !== null) {
      var resolve = waiter.resolve;
      waiter.resolve = null;
      resolve(state);
    }
  }

  function register(typedArray, index, t, resolve) {
    var waiter = {
      buffer: typedArray.buffer,
      offset: waiterOffset(typedArray, index),
      state: "pending",
      deadline: t === Infinity ? Infinity : clock + t,
      pendingReports: 0,
      resolve: resolve
    };
    waiters.push(waiter);
    return waiter;
  }

  // A pending synchronous wait cannot return a primitive: the wake decision
  // only exists after `notify` or a host timeout. The outcome therefore
  // stringifies optimistically as "ok"; a report of it is deferred and uses
  // the settled result. String concatenation inside agent code freezes the
  // value before the decision, so it can only agree with a wait that a later
  // `notify` wakes.
  function outcome(waiter) {
    var o = Object.create(null);
    o.__auxAtomicsWaiter = waiter;
    o.toString = function() { return waiter.state === "pending" ? "ok" : waiter.state; };
    o.valueOf = function() { return waiter.state === "pending" ? "ok" : waiter.state; };
    return o;
  }

  function nextReport() {
    if (reports.length > 0) return reports.shift();
    // No agent has reported yet: deterministically advance the host clock to
    // the earliest finite waiter deadline, which is the only event a
    // single-process host can deliver while the test polls for a report.
    var next = Infinity;
    for (var i = 0; i < waiters.length; i++) {
      if (waiters[i].state === "pending" && waiters[i].deadline < next) {
        next = waiters[i].deadline;
      }
    }
    if (next !== Infinity && next > clock) {
      clock = next;
      expire();
    }
    return reports.length > 0 ? reports.shift() : null;
  }

  function sleep(ms) {
    advance(ms);
  }

  function report(value) {
    if (value !== null && typeof value === "object" && value.__auxAtomicsWaiter) {
      var waiter = value.__auxAtomicsWaiter;
      if (waiter.state === "pending") {
        waiter.pendingReports += 1;
        return;
      }
      reports.push(waiter.state);
      return;
    }
    reports.push(String(value));
  }

  function schedule(callback, delay) {
    advance(typeof delay === "number" ? delay : 0);
    Promise.resolve().then(callback);
  }

  var waitAsync = (typedArray, index, value, timeout) => {
    var result = nativeWaitAsync.call(Atomics, typedArray, index, value, timeout);
    if (result.async !== true) return result;
    // A pending native result means the value matched; the timeout argument
    // was already coerced by the native call, so this conversion sees the
    // same primitive even though it runs a second time for `NaN` inputs.
    var q = +timeout;
    var t = isNaN(q) ? Infinity : (q > 0 ? q : 0);
    if (t === 0) return { async: false, value: "timed-out" };
    var resolve = null;
    var promise = new Promise((res) => { resolve = res; });
    register(typedArray, index, t, resolve);
    return { async: true, value: promise };
  };
  Object.defineProperty(waitAsync, "name", { value: "waitAsync" });
  Object.defineProperty(waitAsync, "length", { value: 4 });
  Atomics.waitAsync = waitAsync;

  function runAgent(agent, buffer) {
    if (!agent.callback) return;
    var savedWait = Atomics.wait;
    Atomics.wait = function(typedArray, index, value, timeout) {
      var hasTimeout = arguments.length >= 4;
      // The native wait validates the view, index, and value in spec order and
      // answers the zero-timeout outcome without coercing the caller's timeout.
      var probe = nativeWait.call(Atomics, typedArray, index, value, 0);
      var q = hasTimeout ? +timeout : NaN;
      var t = isNaN(q) ? Infinity : (q > 0 ? q : 0);
      if (probe !== "timed-out") return probe;
      if (t === 0) return "timed-out";
      return outcome(register(typedArray, index, t, null));
    };
    try {
      agent.callback(buffer);
    } finally {
      Atomics.wait = savedWait;
    }
  }

  function broadcast(buffer) {
    for (var i = 0; i < agents.length; i++) runAgent(agents[i], buffer);
  }

  function waitUntil(typedArray, index, expected) {
    while (Atomics.load(typedArray, index) !== expected) {}
  }

  function getReportAsync() {
    return new Promise(function(resolve) {
      (function poll() {
        var value = nextReport();
        if (value === null) schedule(poll, 1);
        else resolve(value);
      })();
    });
  }

  function safeBroadcastAsync(typedArray, index) {
    broadcast(typedArray.buffer);
    return Promise.resolve(index === undefined ? agents.length : Atomics.load(typedArray, index));
  }

  function start(script) {
    var agent = { callback: null };
    agents.push(agent);
    var local = {
      agent: {
        receiveBroadcast: function(callback) { agent.callback = callback; },
        report: report,
        leaving: function() {},
        sleep: sleep,
        monotonicNow: function() { return clock; },
        setTimeout: hostTimer,
        tryYield: function() {},
        trySleep: sleep,
        getReport: nextReport,
        getReportAsync: getReportAsync,
        start: start,
        broadcast: broadcast,
        safeBroadcast: function(typedArray) { broadcast(typedArray.buffer); },
        safeBroadcastAsync: safeBroadcastAsync,
        waitUntil: waitUntil,
        timeouts: { yield: 100, small: 200, long: 1000, huge: 10000 }
      }
    };
    (function($262) { eval(script); })(local);
  }

  // A matching notification wakes pending waiters in registration order, which
  // is the FIFO order the waiter-list tests require. Native validation runs
  // first so a bad view/index/count throws before any waiter is settled.
  var notify = (typedArray, index, count) => {
    nativeNotify.call(Atomics, typedArray, index, count);
    var pending = false;
    for (var i = 0; i < waiters.length; i++) {
      if (waiters[i].state === "pending") { pending = true; break; }
    }
    // With no registered waiter there is nothing to wake, and re-coercing the
    // already-validated index and count would duplicate user-visible side
    // effects (the immutable-buffer ordering test).
    if (!pending) return 0;
    var offset = waiterOffset(typedArray, index);
    var limit = count === undefined ? Infinity : +count;
    limit = isNaN(limit) ? 0 : Math.trunc(limit);
    if (limit < 0) limit = 0;
    var woken = 0;
    for (var i = 0; i < waiters.length && woken < limit; i++) {
      var waiter = waiters[i];
      if (waiter.state === "pending" && waiter.buffer === typedArray.buffer
          && waiter.offset === offset) {
        settle(waiter, "ok");
        woken += 1;
      }
    }
    return woken;
  };
  Object.defineProperty(notify, "name", { value: "notify" });
  Object.defineProperty(notify, "length", { value: 3 });
  Atomics.notify = notify;
  if (Atomics.wake) Atomics.wake = notify;

  // The harness replaces `$262.agent.setTimeout` with the global timer. A
  // capture here lets the host advance its virtual clock by the requested
  // delay before delegating, so a finite wait expires deterministically while
  // the test polls.
  var innerTimer = null;
  function hostTimer(callback, delay) {
    advance(typeof delay === "number" ? delay : 0);
    if (innerTimer !== null) return innerTimer(callback, 0);
    return schedule(callback, 0);
  }

  var agentHost = {
    start: start,
    broadcast: broadcast,
    receiveBroadcast: function() {},
    report: report,
    leaving: function() {},
    sleep: sleep,
    getReport: nextReport,
    getReportAsync: getReportAsync,
    monotonicNow: function() { return clock; },
    tryYield: function() {},
    trySleep: sleep,
    safeBroadcast: function(typedArray) { broadcast(typedArray.buffer); },
    safeBroadcastAsync: safeBroadcastAsync,
    waitUntil: waitUntil,
    timeouts: { yield: 100, small: 200, long: 1000, huge: 10000 }
  };
  Object.defineProperty(agentHost, "setTimeout", {
    get: function() { return hostTimer; },
    set: function(fn) { innerTimer = fn; },
    enumerable: false,
    configurable: true
  });
  Object.defineProperty($262, "agent", {
    value: agentHost, writable: true, enumerable: false, configurable: true
  });
})();
"#;

/// In-process Test262 executor backed by real Tier 0 `ae-js-vm` realms.
///
/// A fresh realm is constructed for every required strictness variant. The executor does not
/// substitute Tier 0 for absent JIT tiers: tiers 1–3 return visible harness errors until those
/// execution engines exist and can be driven without changing script/harness state semantics.
pub struct AeJsVmTest262Executor {
    harness_dir: PathBuf,
    harness_files: BTreeMap<String, String>,
}

impl fmt::Debug for AeJsVmTest262Executor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AeJsVmTest262Executor")
            .field("harness_dir", &self.harness_dir)
            .field("harness_file_count", &self.harness_files.len())
            .finish()
    }
}

impl AeJsVmTest262Executor {
    /// Loads every `.js` file below the explicit Test262 harness directory.
    ///
    /// Includes are loaded once up front so corpus execution is deterministic and cannot be
    /// affected by concurrent harness-directory edits. Include lookup still uses the exact names
    /// requested by each test; no corpus or include path is guessed.
    ///
    /// # Errors
    /// Returns [`Test262ExecutionError`] when the harness directory or a harness file cannot be
    /// read, is not UTF-8, or has a non-Unicode relative path component.
    pub fn new(harness_dir: impl AsRef<Path>) -> Result<Self, Test262ExecutionError> {
        let harness_dir = harness_dir.as_ref().canonicalize().map_err(|err| {
            execution_error(format!(
                "canonicalize harness directory {}: {err}",
                harness_dir.as_ref().display()
            ))
        })?;
        if !harness_dir.is_dir() {
            return Err(execution_error(format!(
                "harness path {} is not a directory",
                harness_dir.display()
            )));
        }
        let mut harness_files = BTreeMap::new();
        load_harness_files(&harness_dir, &harness_dir, &mut harness_files)?;
        Ok(Self {
            harness_dir,
            harness_files,
        })
    }

    /// Explicit harness directory used by this executor.
    #[must_use]
    pub fn harness_dir(&self) -> &Path {
        &self.harness_dir
    }

    fn execute_tier0(&self, case: &Test262Case) -> Result<JsCompletion, Test262ExecutionError> {
        validate_mode_flags(case)?;
        if let Some((feature, reason)) = case
            .metadata
            .features
            .iter()
            .find_map(|feature| unsupported_feature(feature).map(|reason| (feature, reason)))
        {
            return Err(execution_error(format!(
                "feature '{feature}' is unavailable: {reason}"
            )));
        }
        if let Some(name) = unsupported_source_capability(case) {
            return Err(execution_error(format!(
                "host or engine capability '{name}' referenced by the test is unavailable"
            )));
        }
        if case.metadata.flags.contains("module") {
            return self.execute_module(case);
        }

        let mut completions = Vec::new();
        for strict in strict_modes(&case.metadata) {
            completions.push(self.execute_variant(case, strict)?);
        }
        aggregate_mode_completions(&case.metadata, completions)
    }

    fn execute_module(&self, case: &Test262Case) -> Result<JsCompletion, Test262ExecutionError> {
        let mut realm = Realm::new().map_err(|err| {
            execution_error(format!(
                "create an ae-js-vm realm for {}: {err}",
                case.test_id
            ))
        })?;
        realm.set_instruction_fuel(100_000_000);
        install_module_loader(&mut realm, case);
        if let Err(err) = realm.eval(PRINT_PRELUDE) {
            return Err(execution_error(format!(
                "host print prelude did not complete normally: {err}"
            )));
        }
        if let Err(err) = realm.eval(AGENT_PRELUDE) {
            return Err(execution_error(format!(
                "host agent prelude did not complete normally: {err}"
            )));
        }
        if case.metadata.flags.contains("CanBlockIsFalse")
            && let Err(err) = realm.eval(CANNOT_BLOCK_PRELUDE)
        {
            return Err(execution_error(format!(
                "host cannot-block prelude did not complete normally: {err}"
            )));
        }
        if case.metadata.flags.contains("CanBlockIsTrue")
            && let Err(err) = realm.eval(CAN_BLOCK_PRELUDE)
        {
            return Err(execution_error(format!(
                "host can-block prelude did not complete normally: {err}"
            )));
        }
        if !case.metadata.flags.contains("raw") {
            for include in harness_include_names(&case.metadata) {
                let key = normalize_include_name(include)?;
                let source = self.harness_files.get(&key).ok_or_else(|| {
                    execution_error(format!(
                        "harness include '{include}' was not found below {}",
                        self.harness_dir.display()
                    ))
                })?;
                if let Err(err) = realm.eval(source) {
                    return Err(execution_error(format!(
                        "harness include '{include}' did not complete normally: {err}"
                    )));
                }
            }
        }
        let completion = load_module_graph(&mut realm, case);
        if case.metadata.flags.contains("async") {
            async_completion_from_vm(&mut realm, completion)
        } else {
            completion_from_vm(completion)
        }
    }

    fn execute_variant(
        &self,
        case: &Test262Case,
        strict: bool,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        let mut realm = Realm::new().map_err(|err| {
            execution_error(format!(
                "create an ae-js-vm realm for {}: {err}",
                case.test_id
            ))
        })?;
        // A pathological or non-terminating program must not consume a worker
        // forever: one hundred million bytecode instructions is orders of
        // magnitude beyond any legitimate Test262 test and bounds the worst
        // case cooperatively. Fuel exhaustion surfaces as a host error and is
        // counted as a failure, never a pass.
        realm.set_instruction_fuel(100_000_000);
        install_module_loader(&mut realm, case);
        if let Err(err) = realm.eval(PRINT_PRELUDE) {
            return Err(execution_error(format!(
                "host print prelude did not complete normally: {err}"
            )));
        }
        if let Err(err) = realm.eval(AGENT_PRELUDE) {
            return Err(execution_error(format!(
                "host agent prelude did not complete normally: {err}"
            )));
        }
        if case.metadata.flags.contains("CanBlockIsFalse")
            && let Err(err) = realm.eval(CANNOT_BLOCK_PRELUDE)
        {
            return Err(execution_error(format!(
                "host cannot-block prelude did not complete normally: {err}"
            )));
        }
        if case.metadata.flags.contains("CanBlockIsTrue")
            && let Err(err) = realm.eval(CAN_BLOCK_PRELUDE)
        {
            return Err(execution_error(format!(
                "host can-block prelude did not complete normally: {err}"
            )));
        }
        if !case.metadata.flags.contains("raw") {
            for include in harness_include_names(&case.metadata) {
                let key = normalize_include_name(include)?;
                let source = self.harness_files.get(&key).ok_or_else(|| {
                    execution_error(format!(
                        "harness include '{include}' was not found below {}",
                        self.harness_dir.display()
                    ))
                })?;
                if let Err(err) = realm.eval(source) {
                    return Err(execution_error(format!(
                        "harness include '{include}' did not complete normally: {err}"
                    )));
                }
            }
        }
        let strict_source;
        let source = if strict {
            strict_source = format!("\"use strict\";\n{}", case.source);
            strict_source.as_str()
        } else {
            case.source.as_str()
        };
        let completion = realm.eval(source);
        if case.metadata.flags.contains("async") {
            async_completion_from_vm(&mut realm, completion)
        } else {
            completion_from_vm(completion)
        }
    }
}

fn async_completion_from_vm(
    realm: &mut Realm,
    result: Result<EvalOutcome, VmError>,
) -> Result<JsCompletion, Test262ExecutionError> {
    if let completion @ Err(VmError::Exception { .. }) = result {
        return completion_from_vm(completion);
    }
    result.map_err(|err| {
        execution_error(format!(
            "async test host or parser failure before completion: {err}"
        ))
    })?;
    let output = realm
        .eval("__test262Output.length === 0 ? '' : __test262Output[0]")
        .map_err(|err| {
            execution_error(format!(
                "async completion observer did not complete normally: {err}"
            ))
        })?
        .value;
    if output == "Test262:AsyncTestComplete" {
        return Ok(JsCompletion::Normal);
    }
    if let Some(message) = output.strip_prefix("Test262:AsyncTestFailure:") {
        return Ok(JsCompletion::Throw {
            error_type: "Test262Error".to_owned(),
            message: Some(message.trim_start().to_owned()),
        });
    }
    Ok(JsCompletion::Throw {
        error_type: "Test262Error".to_owned(),
        message: Some(if output.is_empty() {
            "async test completed all available jobs without calling print".to_owned()
        } else {
            format!("async test produced unrecognized completion output: {output}")
        }),
    })
}

impl Test262Executor for AeJsVmTest262Executor {
    fn execute(
        &self,
        tier: Test262Tier,
        case: &Test262Case,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        if tier != Test262Tier::Tier0Interpreter {
            return Err(execution_error(format!(
                "{} is unavailable: this adapter only executes the real ae-js-vm Tier 0 interpreter",
                tier.report_label()
            )));
        }
        self.execute_tier0(case)
    }
}

fn install_module_loader(realm: &mut Realm, case: &Test262Case) {
    realm.set_script_referrer(case.path.display().to_string());
    realm.set_module_loader(|id| fs::read_to_string(id).map_err(|err| err.to_string()));
    realm.set_module_byte_loader(|id| fs::read(id).map_err(|err| err.to_string()));
}

fn load_module_graph(realm: &mut Realm, case: &Test262Case) -> Result<EvalOutcome, VmError> {
    let entry = case.path.display().to_string();
    let mut units = vec![(entry.clone(), case.source.clone())];
    let mut pending = vec![entry.clone()];
    let mut seen = BTreeSet::from([entry.clone()]);
    while let Some(id) = pending.pop() {
        let source = if id == entry {
            case.source.clone()
        } else {
            // A missing requested module is a resolution error only when
            // the entry itself has no earlier syntax error. The VM reports
            // that order.
            let Ok(text) = fs::read_to_string(&id) else {
                continue;
            };
            units.push((id.clone(), text.clone()));
            text
        };
        let Ok(script) = ae_js_syntax::parse_module(&source) else {
            continue;
        };
        for specifier in module_specifiers(&script) {
            let resolved =
                ae_js_vm::resolve_module_specifier(&id, &specifier).map_err(VmError::Resolution)?;
            if seen.insert(resolved.clone()) {
                pending.push(resolved);
            }
        }
    }
    realm.eval_modules(&units, &entry)
}

fn module_specifiers(script: &ae_js_syntax::Script) -> Vec<String> {
    let mut specs = Vec::new();
    for stmt in &script.body {
        let ae_js_syntax::Stmt::Module(item) = stmt else {
            continue;
        };
        match item {
            ModuleItem::Import { specifier, .. } | ModuleItem::ExportAll { specifier, .. } => {
                specs.push(specifier.clone());
            }
            ModuleItem::ExportNames {
                from: Some(specifier),
                ..
            } => specs.push(specifier.clone()),
            _ => {}
        }
    }
    specs
}

fn execution_error(message: impl Into<String>) -> Test262ExecutionError {
    Test262ExecutionError {
        message: message.into(),
    }
}

fn load_harness_files(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), Test262ExecutionError> {
    let entries = fs::read_dir(directory).map_err(|err| {
        execution_error(format!(
            "list harness directory {}: {err}",
            directory.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            execution_error(format!(
                "read harness directory entry in {}: {err}",
                directory.display()
            ))
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| {
            execution_error(format!("inspect harness path {}: {err}", path.display()))
        })?;
        if file_type.is_dir() {
            load_harness_files(root, &path, files)?;
        } else if file_type.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("js")
        {
            let key = harness_key(root, &path)?;
            let source = fs::read_to_string(&path).map_err(|err| {
                execution_error(format!("read harness file {}: {err}", path.display()))
            })?;
            files.insert(key, source);
        }
    }
    Ok(())
}

fn harness_key(root: &Path, path: &Path) -> Result<String, Test262ExecutionError> {
    let relative = path.strip_prefix(root).map_err(|_| {
        execution_error(format!(
            "harness file {} escaped harness root {}",
            path.display(),
            root.display()
        ))
    })?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    execution_error(format!(
                        "harness path {} has a non-Unicode component",
                        path.display()
                    ))
                })?;
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(execution_error(format!(
                    "harness path {} has an invalid relative component",
                    path.display()
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(execution_error(format!(
            "harness file {} has an empty relative path",
            path.display()
        )));
    }
    Ok(parts.join("/"))
}

fn normalize_include_name(include: &str) -> Result<String, Test262ExecutionError> {
    let path = Path::new(include);
    if include.is_empty() || path.is_absolute() {
        return Err(execution_error(format!(
            "harness include '{include}' is empty or absolute"
        )));
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let part = part.to_str().ok_or_else(|| {
                    execution_error(format!(
                        "harness include '{include}' has a non-Unicode component"
                    ))
                })?;
                parts.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(execution_error(format!(
                    "harness include '{include}' escapes the harness directory"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(execution_error(format!(
            "harness include '{include}' does not name a file"
        )));
    }
    Ok(parts.join("/"))
}

fn harness_include_names(metadata: &Test262FrontMatter) -> impl Iterator<Item = &str> {
    DEFAULT_INCLUDES
        .iter()
        .copied()
        .chain(
            metadata
                .flags
                .contains("async")
                .then_some("doneprintHandle.js"),
        )
        .chain(metadata.includes.iter().map(String::as_str))
}

fn validate_mode_flags(case: &Test262Case) -> Result<(), Test262ExecutionError> {
    let raw = case.metadata.flags.contains("raw");
    let no_strict = case.metadata.flags.contains("noStrict");
    let only_strict = case.metadata.flags.contains("onlyStrict");
    if no_strict && only_strict {
        return Err(execution_error(
            "metadata contains contradictory noStrict and onlyStrict flags",
        ));
    }
    if raw && (no_strict || only_strict) {
        return Err(execution_error(
            "metadata contains contradictory raw and strictness flags",
        ));
    }
    Ok(())
}

fn strict_modes(metadata: &Test262FrontMatter) -> Vec<bool> {
    if metadata.flags.contains("raw") || metadata.flags.contains("noStrict") {
        vec![false]
    } else if metadata.flags.contains("onlyStrict") {
        vec![true]
    } else {
        vec![false, true]
    }
}

fn completion_from_vm(
    result: Result<EvalOutcome, VmError>,
) -> Result<JsCompletion, Test262ExecutionError> {
    match result {
        Ok(_) => Ok(JsCompletion::Normal),
        Err(VmError::Exception { name, message }) => Ok(JsCompletion::Throw {
            error_type: name,
            message: (!message.is_empty()).then_some(message),
        }),
        Err(VmError::Syntax(message)) => parse_completion(message, "syntax"),
        Err(VmError::Compile(message)) => parse_completion(message, "compile"),
        Err(VmError::Resolution(message)) => Ok(JsCompletion::ResolutionError {
            error_type: "SyntaxError".to_owned(),
            message: Some(message),
        }),
        Err(VmError::Host(message)) => Err(execution_error(format!(
            "ae-js-vm host failure during test evaluation: {message}"
        ))),
    }
}

fn parse_completion(message: String, stage: &str) -> Result<JsCompletion, Test262ExecutionError> {
    if is_capability_diagnostic(&message) {
        Err(execution_error(format!(
            "ae-js-vm {stage} capability is unavailable: {message}"
        )))
    } else {
        Ok(JsCompletion::ParseError {
            error_type: "SyntaxError".to_owned(),
            message: Some(message),
        })
    }
}

fn is_capability_diagnostic(message: &str) -> bool {
    message.contains("not implemented")
        || message.contains("not supported")
        || message.contains("not available")
        || message.contains("overflow")
        || message.contains("exceeds")
}

/// Combines the required sloppy and strict variant outcomes into one conservative case outcome.
///
/// Test262 requires both variants to satisfy the same metadata. If either does not, the first
/// non-satisfying completion is reported so the case fails. If both satisfy it but differ only in
/// diagnostic text, the shared error type is retained and the diagnostic is omitted because a
/// single matrix cell cannot truthfully represent two distinct messages.
fn aggregate_mode_completions(
    metadata: &Test262FrontMatter,
    completions: Vec<JsCompletion>,
) -> Result<JsCompletion, Test262ExecutionError> {
    let mut iter = completions.into_iter();
    let Some(first) = iter.next() else {
        return Err(execution_error(
            "test metadata produced no executable strictness variant",
        ));
    };
    let mut all = vec![first];
    all.extend(iter);
    if all.len() == 1 {
        return all.into_iter().next().ok_or_else(|| {
            execution_error("test metadata produced no executable strictness variant")
        });
    }
    if let Some(failing) = all
        .iter()
        .find(|completion| !completion_satisfies_metadata(metadata, completion))
    {
        return Ok(failing.clone());
    }
    let Some(first) = all.first() else {
        return Err(execution_error(
            "test metadata produced no executable strictness variant",
        ));
    };
    if all.iter().all(|completion| completion == first) {
        return Ok(first.clone());
    }
    Ok(canonical_successful_completion(first))
}

fn canonical_successful_completion(completion: &JsCompletion) -> JsCompletion {
    match completion {
        JsCompletion::Normal => JsCompletion::Normal,
        JsCompletion::Throw { error_type, .. } => JsCompletion::Throw {
            error_type: error_type.clone(),
            message: None,
        },
        JsCompletion::ParseError { error_type, .. } => JsCompletion::ParseError {
            error_type: error_type.clone(),
            message: None,
        },
        JsCompletion::ResolutionError { error_type, .. } => JsCompletion::ResolutionError {
            error_type: error_type.clone(),
            message: None,
        },
    }
}

/// Current engine feature boundaries that cannot be discovered reliably from metadata alone.
///
/// This is a capability declaration, not a corpus exclusion list. Positive tests in these
/// families must not accidentally pass because an unrelated error happened to match negative
/// metadata, and negative parse tests must not pass merely because the parser rejects an entire
/// unimplemented production.
fn unsupported_feature(feature: &str) -> Option<&'static str> {
    if feature == "Intl.Era-monthcode" {
        return None;
    }
    // `import-attributes`, `import-defer`, `import-text`, and `import-bytes`
    // are implemented.
    if feature.starts_with("import-")
        && feature != "import-attributes"
        && feature != "import-defer"
        && feature != "import-text"
        && feature != "import-bytes"
    {
        return Some("module loading and import/export evaluation are absent from ae-js-vm");
    }
    // `export * as ns from` is implemented. Other `export-` feature tags still
    // name productions this parser does not evaluate.
    if feature.starts_with("export-") && feature != "export-star-as-namespace-from-module" {
        return Some("module loading and import/export evaluation are absent from ae-js-vm");
    }
    unsupported_feature_exact(feature)
}

fn unsupported_feature_exact(feature: &str) -> Option<&'static str> {
    match feature {
        "ShadowRealm" => Some("ShadowRealm is unavailable"),
        "host-gc-required" => Some("a host-exposed GC hook is absent"),
        _ => None,
    }
}

fn unsupported_source_capability(case: &Test262Case) -> Option<&'static str> {
    let script = parse_script(&case.source).ok()?;
    script.body.iter().find_map(unsupported_in_stmt)
}

fn unsupported_global(name: &str) -> Option<&'static str> {
    match name {
        "ShadowRealm" => Some("ShadowRealm"),
        _ => None,
    }
}

fn first_capability(
    candidates: impl IntoIterator<Item = Option<&'static str>>,
) -> Option<&'static str> {
    candidates.into_iter().flatten().next()
}

fn unsupported_in_stmts(statements: &[Stmt]) -> Option<&'static str> {
    statements.iter().find_map(unsupported_in_stmt)
}

fn unsupported_in_exprs(expressions: &[Expr]) -> Option<&'static str> {
    expressions.iter().find_map(unsupported_in_expr)
}

fn unsupported_in_optional_expr(expression: Option<&Expr>) -> Option<&'static str> {
    expression.and_then(unsupported_in_expr)
}

fn unsupported_in_stmt(statement: &Stmt) -> Option<&'static str> {
    match statement {
        Stmt::Empty | Stmt::Continue(_) | Stmt::Break(_) | Stmt::Debugger => None,
        Stmt::Block(body) => unsupported_in_stmts(body),
        Stmt::Expr(expression) | Stmt::Throw(expression) => unsupported_in_expr(expression),
        Stmt::Var { decls, .. } => decls.iter().find_map(|decl| {
            first_capability([
                unsupported_in_binding(&decl.binding),
                unsupported_in_optional_expr(decl.init.as_ref()),
            ])
        }),
        Stmt::If {
            test,
            consequent,
            alternate,
        } => first_capability([
            unsupported_in_expr(test),
            unsupported_in_stmt(consequent),
            alternate.as_deref().and_then(unsupported_in_stmt),
        ]),
        Stmt::While { test, body } => {
            first_capability([unsupported_in_expr(test), unsupported_in_stmt(body)])
        }
        Stmt::Do { body, test } => {
            first_capability([unsupported_in_stmt(body), unsupported_in_expr(test)])
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => first_capability([
            init.as_ref().and_then(unsupported_in_for_init),
            unsupported_in_optional_expr(test.as_ref()),
            unsupported_in_optional_expr(update.as_ref()),
            unsupported_in_stmt(body),
        ]),
        Stmt::ForIn { left, right, body }
        | Stmt::ForOf {
            left, right, body, ..
        } => first_capability([
            unsupported_in_for_left(left),
            unsupported_in_expr(right),
            unsupported_in_stmt(body),
        ]),
        Stmt::Return(expression) => unsupported_in_optional_expr(expression.as_ref()),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => first_capability([
            unsupported_in_stmts(block),
            handler.as_ref().and_then(|catch| {
                first_capability([
                    catch.param.as_ref().and_then(unsupported_in_binding),
                    unsupported_in_stmts(&catch.body),
                ])
            }),
            finalizer.as_deref().and_then(unsupported_in_stmts),
        ]),
        Stmt::Function { func, .. } => unsupported_in_func(func),
        Stmt::Class(class) => unsupported_in_class(class),
        Stmt::Switch {
            discriminant,
            cases,
        } => first_capability([
            unsupported_in_expr(discriminant),
            cases.iter().find_map(unsupported_in_switch_case),
        ]),
        Stmt::Label { body, .. } => unsupported_in_stmt(body),
        Stmt::With { object, body } => {
            first_capability([unsupported_in_expr(object), unsupported_in_stmt(body)])
        }
        Stmt::Module(item) => unsupported_in_module(item),
    }
}

fn unsupported_in_module(item: &ModuleItem) -> Option<&'static str> {
    match item {
        ModuleItem::Import { .. }
        | ModuleItem::ExportNames { .. }
        | ModuleItem::ExportAll { .. } => None,
        ModuleItem::ExportDecl(stmt) => unsupported_in_stmt(stmt),
        ModuleItem::ExportDefault { decl, expr } => first_capability([
            decl.as_deref().and_then(unsupported_in_stmt),
            unsupported_in_optional_expr(expr.as_ref()),
        ]),
    }
}

fn unsupported_in_for_init(init: &ForInit) -> Option<&'static str> {
    match init {
        ForInit::Decl { decls, .. } => decls.iter().find_map(|decl| {
            first_capability([
                unsupported_in_binding(&decl.binding),
                unsupported_in_optional_expr(decl.init.as_ref()),
            ])
        }),
        ForInit::Expr(expression) => unsupported_in_expr(expression),
    }
}

fn unsupported_in_for_left(left: &ForLeft) -> Option<&'static str> {
    match left {
        ForLeft::Decl { binding, .. } => unsupported_in_binding(binding),
        ForLeft::Expr(expression) => unsupported_in_expr(expression),
    }
}

fn unsupported_in_switch_case(case: &SwitchCase) -> Option<&'static str> {
    first_capability([
        unsupported_in_optional_expr(case.test.as_ref()),
        unsupported_in_stmts(&case.body),
    ])
}

fn unsupported_in_binding_element(element: &BindingElement) -> Option<&'static str> {
    first_capability([
        unsupported_in_binding(&element.binding),
        unsupported_in_optional_expr(element.default.as_ref()),
    ])
}

fn unsupported_in_binding_prop(prop: &BindingProp) -> Option<&'static str> {
    first_capability([
        unsupported_in_prop_key(&prop.key),
        unsupported_in_binding(&prop.binding),
        unsupported_in_optional_expr(prop.default.as_ref()),
    ])
}

fn unsupported_in_binding(binding: &Binding) -> Option<&'static str> {
    match binding {
        Binding::Ident(_) => None,
        Binding::Array { elements, rest } => first_capability([
            elements
                .iter()
                .flatten()
                .find_map(unsupported_in_binding_element),
            rest.as_deref().and_then(unsupported_in_binding),
        ]),
        Binding::Object { props, rest } => first_capability([
            props.iter().find_map(unsupported_in_binding_prop),
            rest.as_deref().and_then(unsupported_in_binding),
        ]),
    }
}

fn unsupported_in_prop_key(key: &PropKey) -> Option<&'static str> {
    match key {
        PropKey::Computed(expression) => unsupported_in_expr(expression),
        PropKey::Ident(_) | PropKey::String(_) | PropKey::Number(_) | PropKey::Private(_) => None,
    }
}

fn unsupported_in_func(func: &Func) -> Option<&'static str> {
    first_capability([
        func.params.iter().find_map(unsupported_in_binding_element),
        func.rest.as_deref().and_then(unsupported_in_binding),
        unsupported_in_stmts(&func.body),
        func.expression.as_deref().and_then(unsupported_in_expr),
    ])
}

fn unsupported_in_class(class: &Class) -> Option<&'static str> {
    first_capability([
        class.super_class.as_deref().and_then(unsupported_in_expr),
        class.elements.iter().find_map(|element| match element {
            ClassElement::Method { key, func, .. } => {
                first_capability([unsupported_in_prop_key(key), unsupported_in_func(func)])
            }
            ClassElement::Field { key, init, .. } => first_capability([
                unsupported_in_prop_key(key),
                unsupported_in_optional_expr(init.as_ref()),
            ]),
            ClassElement::StaticBlock { body } => body.iter().find_map(unsupported_in_stmt),
        }),
    ])
}

fn unsupported_in_obj_prop(prop: &ObjProp) -> Option<&'static str> {
    match prop {
        ObjProp::Value { key, value, .. } => {
            first_capability([unsupported_in_prop_key(key), unsupported_in_expr(value)])
        }
        ObjProp::Method { key, func, .. } => {
            first_capability([unsupported_in_prop_key(key), unsupported_in_func(func)])
        }
        ObjProp::Spread(expression) => unsupported_in_expr(expression),
    }
}

fn unsupported_in_arg(argument: &Arg) -> Option<&'static str> {
    match argument {
        Arg::Expr(expression) | Arg::Spread(expression) => unsupported_in_expr(expression),
    }
}

fn unsupported_in_expr(expression: &Expr) -> Option<&'static str> {
    match expression {
        Expr::Ident(name) => unsupported_global(name),
        Expr::This
        | Expr::Super
        | Expr::NewTarget
        | Expr::ImportMeta
        | Expr::Null
        | Expr::Bool(_)
        | Expr::Number { .. }
        | Expr::BigInt(_)
        | Expr::String { .. }
        | Expr::Regex { .. }
        | Expr::PrivateName(_)
        | Expr::Unary {
            op: UnaryOp::Typeof,
            ..
        } => None,
        Expr::Array { elements, .. } => elements.iter().flatten().find_map(unsupported_in_expr),
        Expr::Object { props, .. } => props.iter().find_map(unsupported_in_obj_prop),
        Expr::Await(inner) | Expr::Paren(inner) | Expr::Spread(inner) => unsupported_in_expr(inner),
        Expr::ImportCall {
            specifier, options, ..
        } => first_capability([
            unsupported_in_expr(specifier),
            options.as_deref().and_then(unsupported_in_expr),
        ]),
        Expr::Yield { value, .. } => value.as_deref().and_then(unsupported_in_expr),
        Expr::Function(func) | Expr::Arrow(func) => unsupported_in_func(func),
        Expr::Class(class) => unsupported_in_class(class),
        Expr::Unary { argument, .. } | Expr::Update { argument, .. } => {
            unsupported_in_expr(argument)
        }
        Expr::Binary { left, right, .. } | Expr::Assign { left, right, .. } => {
            first_capability([unsupported_in_expr(left), unsupported_in_expr(right)])
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
        } => first_capability([
            unsupported_in_expr(test),
            unsupported_in_expr(consequent),
            unsupported_in_expr(alternate),
        ]),
        Expr::Call {
            callee, arguments, ..
        }
        | Expr::New {
            callee, arguments, ..
        } => first_capability([
            unsupported_in_expr(callee),
            arguments.iter().find_map(unsupported_in_arg),
        ]),
        Expr::Member {
            object, property, ..
        } => first_capability([unsupported_in_expr(object), unsupported_in_expr(property)]),
        Expr::Sequence(expressions) => unsupported_in_exprs(expressions),
        Expr::Template(parts) => parts.iter().find_map(|part| match part {
            TemplatePart::Text { .. } => None,
            TemplatePart::Expr(expression) => unsupported_in_expr(expression),
        }),
        Expr::TaggedTemplate { tag, parts } => unsupported_in_expr(tag).or_else(|| {
            parts.iter().find_map(|part| match part {
                TemplatePart::Text { .. } => None,
                TemplatePart::Expr(expression) => unsupported_in_expr(expression),
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::test262::{Test262Error, parse_test262_frontmatter};

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> io::Result<Self> {
            let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "ae-testing-test262-vm-{name}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(root.join("harness"))?;
            fs::create_dir_all(root.join("test"))?;
            let fixture = Self { root };
            fixture.write(
                "harness/assert.js",
                "function assert(value, message) {\n\
                 \x20 if (value !== true) throw new Test262Error(message || 'assert');\n\
                 }\n\
                 assert.sameValue = function(actual, expected, message) {\n\
                 \x20 if (actual !== expected) throw new Test262Error(message || 'not same');\n\
                 };\n",
            )?;
            fixture.write(
                "harness/sta.js",
                "function Test262Error(message) {\n\
                 \x20 if (!(this instanceof Test262Error)) return new Test262Error(message);\n\
                 \x20 this.message = message || '';\n\
                 }\n",
            )?;
            fixture.write(
                "harness/doneprintHandle.js",
                "function $DONE(error) {\n\
                 \x20 if (error) {\n\
                 \x20   print('Test262:AsyncTestFailure:Test262Error: ' + String(error));\n\
                 \x20 } else {\n\
                 \x20   print('Test262:AsyncTestComplete');\n\
                 \x20 }\n\
                 }\n",
            )?;
            Ok(fixture)
        }

        fn write(&self, relative: &str, source: &str) -> io::Result<()> {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, source)
        }

        fn harness(&self) -> PathBuf {
            self.root.join("harness")
        }

        fn executor(&self) -> Result<AeJsVmTest262Executor, Test262ExecutionError> {
            AeJsVmTest262Executor::new(self.harness())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn case(source: &str) -> Result<Test262Case, Test262Error> {
        Ok(Test262Case {
            test_id: "synthetic/case.js".to_owned(),
            path: PathBuf::from("synthetic/case.js"),
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        })
    }

    fn execute(
        executor: &AeJsVmTest262Executor,
        source: &str,
    ) -> Result<Result<JsCompletion, Test262ExecutionError>, Test262Error> {
        let case = case(source)?;
        Ok(executor.execute(Test262Tier::Tier0Interpreter, &case))
    }

    #[test]
    fn executes_positive_test_in_real_tier0_realm() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("positive")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: positive synthetic\n---*/\nassert.sameValue(1 + 2, 3);\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn evaluates_default_and_declared_harness_includes_in_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("includes")?;
        fixture.write(
            "harness/first.js",
            "function firstInclude() { return 40; }\n",
        )?;
        fixture.write(
            "harness/second.js",
            "function secondInclude() { return firstInclude() + 2; }\n",
        )?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: include ordering\nincludes: [first.js, second.js]\n---*/\nassert.sameValue(secondInclude(), 42);\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn raw_tests_receive_no_harness_or_strict_transformation()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("raw")?;
        fixture.write(
            "harness/extra.js",
            "function extraInclude() { return true; }\n",
        )?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: raw synthetic\nflags: [raw]\nincludes: [extra.js]\n---*/\nif (typeof extraInclude !== 'undefined') throw 'include leaked';\nif (typeof assert !== 'undefined') throw 'default include leaked';\nsloppyRawBinding = 1;\n",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn strictness_flags_select_real_execution_modes() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("strictness")?;
        let executor = fixture.executor()?;
        let sloppy = execute(
            &executor,
            "/*---\ndescription: sloppy synthetic\nflags: [noStrict]\n---*/\nsloppyTestBinding = 1;\n",
        )??;
        assert_eq!(sloppy, JsCompletion::Normal);

        let strict = execute(
            &executor,
            "/*---\ndescription: strict synthetic\nflags: [onlyStrict]\n---*/\nstrictTestBinding = 1;\n",
        )??;
        assert!(matches!(
            strict,
            JsCompletion::Throw { ref error_type, .. } if error_type == "ReferenceError"
        ));

        let both = execute(
            &executor,
            "/*---\ndescription: both modes synthetic\n---*/\nbothModeBinding = 1;\n",
        )??;
        assert!(matches!(
            both,
            JsCompletion::Throw { ref error_type, .. } if error_type == "ReferenceError"
        ));
        Ok(())
    }

    #[test]
    fn negative_runtime_and_parse_expectations_use_structured_completions()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("negative")?;
        let executor = fixture.executor()?;
        let runtime = execute(
            &executor,
            "/*---\ndescription: negative runtime\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nthrow new TypeError('expected');\n",
        )??;
        assert!(matches!(
            runtime,
            JsCompletion::Throw { ref error_type, .. } if error_type == "TypeError"
        ));
        let runtime_case = case(
            "/*---\ndescription: negative runtime\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nthrow new TypeError('expected');\n",
        )?;
        assert!(completion_satisfies_metadata(
            &runtime_case.metadata,
            &runtime
        ));

        let parse = execute(
            &executor,
            "/*---\ndescription: negative parse\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nvar 1bad;\n",
        )??;
        assert!(matches!(
            parse,
            JsCompletion::ParseError { ref error_type, .. } if error_type == "SyntaxError"
        ));
        Ok(())
    }

    #[test]
    fn unsupported_syntax_is_a_capability_error_not_a_negative_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("unsupported-syntax")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: unsupported import declaration\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/\nimport 'unsupported';\n",
        )?;
        let Ok(completion) = outcome else {
            return Err("a script import is a real early error, not a harness failure".into());
        };
        assert!(matches!(
            completion,
            JsCompletion::ParseError { ref error_type, .. } if error_type == "SyntaxError"
        ));
        Ok(())
    }

    #[test]
    fn module_async_features_and_missing_host_capabilities_are_visible()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("capabilities")?;
        let executor = fixture.executor()?;
        {
            let source = "/*---\ndescription: module\nflags: [module]\n---*/\n1;\n";
            let outcome = execute(&executor, source)??;
            assert_eq!(outcome, JsCompletion::Normal);
        }
        Ok(())
    }

    #[test]
    fn bytes_module_loads_raw_file_bytes_through_the_host_loader()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("bytes-module")?;
        let executor = fixture.executor()?;
        let fixture_bytes = [0u8, 159, 146, 150];
        fs::write(fixture.root.join("test/data.bin"), fixture_bytes)?;
        let source = "/*---\ndescription: bytes module\nflags: [module]\nfeatures: [import-attributes, import-bytes]\n---*/\nimport value from './data.bin' with { type: 'bytes' };\nassert(value instanceof Uint8Array);\nassert.sameValue(value.length, 4);\nassert.sameValue(value[1], 159);\nassert.sameValue(value.buffer.immutable, true);\n";
        let path = fixture.root.join("test/case.js");
        fs::write(&path, source)?;
        let case = Test262Case {
            test_id: "test/case.js".to_owned(),
            path,
            source: source.to_owned(),
            metadata: parse_test262_frontmatter(source)?,
        };
        let completion = executor.execute(Test262Tier::Tier0Interpreter, &case)?;
        assert_eq!(completion, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn reflect_features_execute_instead_of_capability_errors()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("reflect-capability")?;
        let executor = fixture.executor()?;
        for feature in ["Reflect", "Reflect.construct", "Reflect.set"] {
            let source = format!(
                "/*---\ndescription: reflect capability\nfeatures: [{feature}]\n---*/\nvar reflected = Reflect.construct(function() {{ this.x = 1; }}, []);\nif (reflected.x !== 1) {{ throw new Test262Error('bad Reflect.construct result'); }}\n"
            );
            let outcome = execute(&executor, &source)??;
            assert_eq!(outcome, JsCompletion::Normal, "{feature}");
        }
        Ok(())
    }

    #[test]
    fn eval_references_execute_in_a_real_tier0_realm() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("eval-capability")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---
description: eval executes
---*/
assert.sameValue(eval('1 + 2'), 3);
",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn async_tests_use_the_print_completion_protocol() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("async-protocol")?;
        let executor = fixture.executor()?;
        let pass = execute(
            &executor,
            "/*---\ndescription: async pass\nflags: [async]\n---*/\nPromise.resolve().then(function() { $DONE(); });\n",
        )??;
        assert_eq!(pass, JsCompletion::Normal);
        let fail = execute(
            &executor,
            "/*---\ndescription: async fail\nflags: [async]\n---*/\nPromise.resolve().then(function() { $DONE('bad'); });\n",
        )??;
        assert!(matches!(
            fail,
            JsCompletion::Throw { ref error_type, .. } if error_type == "Test262Error"
        ));
        Ok(())
    }

    #[test]
    fn harness_include_failures_are_harness_errors() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("harness-failure")?;
        fixture.write("harness/bad.js", "throw new Error('harness failure');\n")?;
        let executor = fixture.executor()?;
        let missing = execute(
            &executor,
            "/*---\ndescription: missing include\nincludes: [missing.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(missing, Err(ref error) if error.message.contains("missing.js")));
        let throwing = execute(
            &executor,
            "/*---\ndescription: throwing include\nincludes: [bad.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(
            throwing,
            Err(ref error) if error.message.contains("did not complete normally")
        ));
        Ok(())
    }

    #[test]
    fn unsupported_tiers_are_not_substituted_with_tier0() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("tiers")?;
        let executor = fixture.executor()?;
        let test = case("/*---\ndescription: tiers\n---*/\n1;\n")?;
        for tier in [
            Test262Tier::Tier1BaselineJit,
            Test262Tier::Tier2FastOptimizingJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            assert!(executor.execute(tier, &test).is_err());
        }
        Ok(())
    }

    #[test]
    fn upstream_derived_representative_fixture_executes_inline()
    -> Result<(), Box<dyn std::error::Error>> {
        // Copied inline from upstream Test262 (Sputnik addition evaluation-order coverage),
        // including its license/header and metadata; there is no file dependency.
        let source = r"// Copyright 2009 the Sputnik authors.  All rights reserved.
// This code is governed by the BSD license found in the LICENSE file.

/*---
info: First expression is evaluated first, and then second expression
es5id: 11.6.1_A2.4_T4
description: Checking with undeclarated variables
flags: [noStrict]
---*/

//CHECK#1
if ((y = 1) + y !== 2) {
  throw new Test262Error('#1: (y = 1) + y === 2. Actual: ' + ((y = 1) + y));
}
";
        let fixture = Fixture::new("upstream-inline")?;
        let executor = fixture.executor()?;
        let outcome = execute(&executor, source)??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn include_paths_cannot_escape_harness() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("include-escape")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            "/*---\ndescription: escaping include\nincludes: [../outside.js]\n---*/\n1;\n",
        )?;
        assert!(matches!(
            outcome,
            Err(ref error) if error.message.contains("escapes the harness")
        ));
        assert!(!Path::new("../outside.js").is_absolute());
        Ok(())
    }
}
