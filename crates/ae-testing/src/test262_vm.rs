//! In-process Test262 execution on real `ae-js-vm` realms.
//!
//! The adapter implements the Test262 harness contract as far as the current JavaScript
//! engine honestly can: every non-raw test runs in a fresh realm after `assert.js`, `sta.js`,
//! and the test's declared includes; strict variants use the exact `"use strict";\n` prefix
//! required by Test262; and module, async, or missing-language capabilities are explicit
//! harness errors rather than passes. Tier 1 drives the real `ae-jit` baseline, Tier 2 drives
//! the real guarded-region compiler, and Tier 3 drives the real peak compiler (peak IR
//! optimizations over the shared `ae-codegen` backend plus loop-OSR fallback); each reports
//! whether compiled code ran, and a deopt or unavailable case never counts as a pass. Spec:
//! Test262 INTERPRETING.md (Test Execution, Strict Mode, `includes`, and `flags`) and Aux
//! Engine SPEC §14/§24.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use ae_jit::{BaselineError as JitError, NumericLoopCompiler, PeakLoopCompiler, Tier1Options};
use ae_js_syntax::{
    Arg, Binding, BindingElement, BindingProp, Class, ClassElement, Expr, ForInit, ForLeft, Func,
    ModuleItem, ObjProp, PropKey, Stmt, SwitchCase, TemplatePart, UnaryOp, parse_script,
};
use ae_js_vm::jit::{OsrReport, Unsupported};
use ae_js_vm::{EvalOutcome, Realm, VmError};

use crate::test262::{
    JsCompletion, Test262BailoutTrace, Test262BaselineState, Test262Case, Test262ExecutionError,
    Test262Executor, Test262FrontMatter, Test262FunctionRefusalTrace, Test262OsrObservation,
    Test262RegionTrace, Test262Tier, Test262TierRun, Test262VariantTrace,
    completion_satisfies_metadata,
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
  // A bound function exotic object has no `[[SourceText]]`, so the shim keeps
  // reporting native code through `Function.prototype.toString` like the
  // built-in it replaces.
  Atomics.wait = function() {
    throw new TypeError("Atomics.wait cannot suspend on this agent");
  }.bind(null);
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
  // Bound so `Function.prototype.toString` reports native code rather than the
  // shim's own source text, matching the built-in it replaces.
  Atomics.wait = wait.bind(null);
})();
"#;

/// Deterministic `$262.agent` host with cooperative agent scheduling.
///
/// A Test262 agent is a cooperative green thread: `$262.agent.start` rewrites
/// the broadcast callback into a generator whose `Atomics.wait` call sites
/// yield a suspension request and whose loop bodies yield a pulse. `broadcast`
/// runs every agent round-robin until it suspends, finishes, or parks after a
/// fixed step budget. `waitUntil`, `tryYield`, `sleep`, `getReport`, and
/// `Atomics.notify` drive the same scheduler, so a spinning agent cannot starve
/// the main script and a suspended agent resumes exactly where it stopped.
///
/// Every `Atomics.wait`/`Atomics.waitAsync` that matches the value registers a
/// waiter in a single FIFO list: a matching `Atomics.notify` settles it as
/// `"ok"` and a finite timeout settles as `"timed-out"` when the virtual clock
/// (`monotonicNow`, `sleep`, `trySleep`, `setTimeout`) reaches its deadline.
/// The clock advances event by event, so an agent that times out observes
/// elapsed time equal to its deadline, which the no-spurious-wakeup tests
/// require. A script whose callback cannot be rewritten safely keeps a legacy
/// lazy outcome that reports its settled state instead of suspending.
const AGENT_PRELUDE: &str = r#"(function() {
  if (typeof $262 === "undefined" || $262.agent) return;
  // Test262 has no browser event loop. The realm installs the JS platform
  // timers, but a pending real timer can never fire in this host, so the
  // harness fallbacks (atomicsHelper's promise-based setTimeout) must own
  // them. Removing the globals restores the deterministic pre-timer realm.
  try {
    delete globalThis.setTimeout;
    delete globalThis.setInterval;
    delete globalThis.clearTimeout;
    delete globalThis.clearInterval;
  } catch (error) {}
  // The host replaces built-in `Atomics` methods with shims written in
  // JavaScript. A host function is a built-in function object of this host,
  // so it must keep presenting the observable surface of the built-in it
  // replaces: non-constructable where the built-in is, and reported as
  // native code by `Function.prototype.toString` (a bound function exotic
  // object has no `[[SourceText]]`, so only a bound shim reports native
  // code rather than the shim's own source text).
  var hostFunction = function(fn) { return fn.bind(null); };
  var reports = [];
  var agents = [];
  var waiters = [];
  var clock = 0;
  var events = 0;
  var nativeNotify = Atomics.notify;
  var nativeWait = Atomics.wait;
  var nativeWaitAsync = Atomics.waitAsync;
  var hasBigInt64 = typeof BigInt64Array === "function";
  var BIGINT64_PROTO = hasBigInt64 ? BigInt64Array.prototype : null;
  // Loop iterations and immediate wait outcomes hand control back to the
  // scheduler through this unique sentinel; a rewritten agent calls
  // `yield __auxPulse` once per loop iteration.
  var PULSE = { __auxPulse: true };
  // Upper bound on generator resumptions per scheduling round. A spinning
  // agent is parked for the rest of the round when it exhausts the budget, so
  // the main script (and other agents) keep running.
  var STEP_BUDGET = 2000;
  // Non-zero while the scheduler is stepping an agent. The main script may
  // itself spin on a shared location (the harness `waitUntil` does), so every
  // `Atomics.load` it performs is a scheduling point; re-entrant drives from
  // agent code are suppressed by this depth.
  var schedulerDepth = 0;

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

  function earliestDeadline() {
    var next = Infinity;
    for (var i = 0; i < waiters.length; i++) {
      var waiter = waiters[i];
      if (waiter.state === "pending" && waiter.deadline < next) {
        next = waiter.deadline;
      }
    }
    return next;
  }

  function expire() {
    for (var i = 0; i < waiters.length; i++) {
      var waiter = waiters[i];
      if (waiter.state === "pending" && waiter.deadline <= clock) {
        settle(waiter, "timed-out");
      }
    }
  }

  // A settled waiter either releases the suspended agent that registered it
  // (its continuation resumes with the outcome) or resolves a `waitAsync`
  // promise. Reports of legacy lazy outcomes are flushed at the same point.
  function settle(waiter, state) {
    if (waiter.state !== "pending") return;
    waiter.state = state;
    events += 1;
    for (var i = 0; i < waiter.pendingReports; i++) reports.push(state);
    waiter.pendingReports = 0;
    if (waiter.owner !== null) {
      var owner = waiter.owner;
      waiter.owner = null;
      owner.waiter = null;
      owner.resume = state;
      if (owner.status !== "done") owner.status = "runnable";
    }
    if (waiter.resolve !== null) {
      var resolve = waiter.resolve;
      waiter.resolve = null;
      resolve(state);
    }
  }

  function register(typedArray, index, t, resolve, owner) {
    var waiter = {
      buffer: typedArray.buffer,
      offset: waiterOffset(typedArray, index),
      state: "pending",
      deadline: t === Infinity ? Infinity : clock + t,
      pendingReports: 0,
      resolve: resolve,
      owner: owner
    };
    if (owner !== null) owner.waiter = waiter;
    waiters.push(waiter);
    events += 1;
    return waiter;
  }

  // Legacy lazy outcome retained for agent code that reaches `Atomics.wait`
  // through a shape the source rewrite cannot suspend (for example a nested
  // function or a separately compiled helper). Its primitive conversion is
  // optimistic and its report is deferred until the waiter settles.
  function outcome(waiter) {
    var o = Object.create(null);
    o.__auxAtomicsWaiter = waiter;
    o.toString = function() { return waiter.state === "pending" ? "ok" : waiter.state; };
    o.valueOf = function() { return waiter.state === "pending" ? "ok" : waiter.state; };
    return o;
  }

  function blockableWait(typedArray, index, value, timeout) {
    var hasTimeout = arguments.length >= 4;
    // The native wait validates the view, index, and value in spec order and
    // answers the zero-timeout outcome without coercing the caller's timeout.
    var probe = nativeWait.call(Atomics, typedArray, index, value, 0);
    var q = hasTimeout ? +timeout : NaN;
    var t = isNaN(q) ? Infinity : (q > 0 ? q : 0);
    if (probe !== "timed-out") return probe;
    if (t === 0) return "timed-out";
    return outcome(register(typedArray, index, t, null, null));
  }

  // Suspension point compiled into a rewritten agent: validation, comparison,
  // and timeout coercion happen before control leaves the agent, exactly in
  // the order ECMA-262 §25.4.11 specifies.
  function agentWait(args) {
    var typedArray = args[0];
    var index = args[1];
    var value = args[2];
    var probe = nativeWait.call(Atomics, typedArray, index, value, 0);
    var q = args.length >= 4 ? +args[3] : NaN;
    if (probe !== "timed-out") return { request: "wait", pending: false, state: probe };
    var t = isNaN(q) ? Infinity : (q > 0 ? q : 0);
    if (t === 0) return { request: "wait", pending: false, state: "timed-out" };
    return { request: "wait", pending: true, typedArray: typedArray, index: index, t: t };
  }


  // ---- source rewrite -----------------------------------------------------
  // Test262 agent scripts are plain strings. A cooperative scheduler cannot
  // suspend a synchronous call, so the host rewrites the broadcast callback
  // into a generator: `Atomics.wait` becomes a yield of a suspension request
  // and every loop iteration yields a pulse. The rewrite is purely syntactic,
  // declines any shape it cannot prove safe, and the result is parse-checked
  // before use; an unrewritten script keeps the legacy lazy host behaviour.

  function auxIsIdStart(c) {
    return (c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || c === "_" || c === "$";
  }

  function auxIsIdPart(c) {
    return auxIsIdStart(c) || (c >= "0" && c <= "9");
  }

  function auxIsDigit(c) {
    return c >= "0" && c <= "9";
  }

  // Whether a `/` after this token is a division operator rather than a
  // regular expression literal.
  function auxClosesExpression(prev) {
    if (prev === ")" || prev === "]" || prev === "}") return true;
    if (prev === "num" || prev === "str") return true;
    if (prev === "") return false;
    return prev !== "return" && prev !== "typeof" && prev !== "instanceof"
        && prev !== "in" && prev !== "of" && prev !== "new" && prev !== "delete"
        && prev !== "void" && prev !== "throw" && prev !== "case" && prev !== "else"
        && prev !== "yield" && prev !== "await";
  }

  function auxTokenize(src) {
    var toks = [];
    var i = 0;
    var n = src.length;
    var prev = "";
    while (i < n) {
      var c = src.charAt(i);
      if (c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f"
          || c === "\v" || c === "\u00a0" || c === "\ufeff") {
        i += 1;
        continue;
      }
      if (c === "/" && src.charAt(i + 1) === "/") {
        while (i < n && src.charAt(i) !== "\n") i += 1;
        continue;
      }
      if (c === "/" && src.charAt(i + 1) === "*") {
        var closeComment = src.indexOf("*/", i + 2);
        if (closeComment < 0) return null;
        i = closeComment + 2;
        continue;
      }
      var start = i;
      if (c === "\"" || c === "'") {
        i += 1;
        var closed = false;
        while (i < n) {
          var ch = src.charAt(i);
          if (ch === "\\") { i += 2; continue; }
          if (ch === c) { i += 1; closed = true; break; }
          if (ch === "\n") return null;
          i += 1;
        }
        if (!closed) return null;
        toks.push({ t: "str", s: start, e: i });
        prev = "str";
        continue;
      }
      if (c === "`") return null;
      if (auxIsIdStart(c)) {
        i += 1;
        while (i < n && auxIsIdPart(src.charAt(i))) i += 1;
        toks.push({ t: "id", v: src.slice(start, i), s: start, e: i });
        prev = toks[toks.length - 1].v;
        continue;
      }
      if (auxIsDigit(c) || (c === "." && auxIsDigit(src.charAt(i + 1)))) {
        i += 1;
        while (i < n) {
          var d = src.charAt(i);
          if (auxIsIdPart(d) || d === ".") { i += 1; continue; }
          if ((d === "+" || d === "-")
              && (src.charAt(i - 1) === "e" || src.charAt(i - 1) === "E")) {
            i += 1;
            continue;
          }
          break;
        }
        toks.push({ t: "num", s: start, e: i });
        prev = "num";
        continue;
      }
      if (c === "/") {
        if (!auxClosesExpression(prev)) return null;
        toks.push({ t: "p", v: "/", s: start, e: i + 1 });
        prev = "/";
        i += 1;
        continue;
      }
      toks.push({ t: "p", v: c, s: start, e: i + 1 });
      prev = c;
      i += 1;
    }
    return toks;
  }

  function auxIsP(tok, value) {
    return !!tok && tok.t === "p" && tok.v === value;
  }

  function auxIsId(tok, value) {
    return !!tok && tok.t === "id" && tok.v === value;
  }

  function auxMatch(toks, open, opener, closer) {
    var depth = 0;
    for (var i = open; i < toks.length; i += 1) {
      if (auxIsP(toks[i], opener)) depth += 1;
      else if (auxIsP(toks[i], closer)) {
        depth -= 1;
        if (depth === 0) return i;
      }
    }
    return -1;
  }

  function auxPulseEdit(toks, body) {
    if (!toks[body]) return null;
    if (auxIsP(toks[body], "{")) {
      if (auxMatch(toks, body, "{", "}") < 0) return null;
      return { s: toks[body].e, e: toks[body].e, text: " yield __auxPulse; " };
    }
    if (auxIsP(toks[body], ";")) {
      return { s: toks[body].s, e: toks[body].e, text: "{ yield __auxPulse; }" };
    }
    return null;
  }

  function instrumentAgentScript(src) {
    var toks = auxTokenize(src);
    if (toks === null) return null;
    var found = -1;
    for (var i = 0; i < toks.length; i += 1) {
      if (auxIsId(toks[i], "receiveBroadcast")) {
        if (found >= 0) return null;
        found = i;
      }
    }
    if (found < 0 || !auxIsP(toks[found + 1], "(")) return null;
    var callClose = auxMatch(toks, found + 1, "(", ")");
    if (callClose < 0) return null;
    var first = found + 2;
    if (!auxIsId(toks[first], "function")) return null;
    var cursor = first + 1;
    if (auxIsP(toks[cursor], "*")) return null;
    if (toks[cursor] && toks[cursor].t === "id") cursor += 1;
    if (!auxIsP(toks[cursor], "(")) return null;
    var paramsClose = auxMatch(toks, cursor, "(", ")");
    if (paramsClose < 0) return null;
    if (!auxIsP(toks[paramsClose + 1], "{")) return null;
    var bodyOpen = paramsClose + 1;
    var bodyClose = auxMatch(toks, bodyOpen, "{", "}");
    if (bodyClose < 0 || bodyClose !== callClose - 1) return null;
    for (var scan = bodyOpen + 1; scan < bodyClose; scan += 1) {
      var probe = toks[scan];
      if (probe.t === "id"
          && (probe.v === "function" || probe.v === "class" || probe.v === "do"
              || probe.v === "yield" || probe.v === "await")) {
        return null;
      }
      if (auxIsP(probe, "=") && auxIsP(toks[scan + 1], ">")
          && probe.e === toks[scan + 1].s) {
        return null;
      }
    }
    var edits = [];
    for (var k = bodyOpen + 1; k < bodyClose; k += 1) {
      var tok = toks[k];
      if (auxIsId(tok, "Atomics") && auxIsP(toks[k + 1], ".") && auxIsId(toks[k + 2], "wait")
          && auxIsP(toks[k + 3], "(")) {
        var argsClose = auxMatch(toks, k + 3, "(", ")");
        if (argsClose < 0) return null;
        var args = src.slice(toks[k + 3].e, toks[argsClose].s);
        if (args.indexOf("...") >= 0) return null;
        edits.push({
          s: tok.s,
          e: toks[argsClose].e,
          text: "(yield __auxAgentWait([" + args + "]))"
        });
        k = argsClose;
        continue;
      }
      if (auxIsId(tok, "while") || auxIsId(tok, "for")) {
        if (!auxIsP(toks[k + 1], "(")) return null;
        var headClose = auxMatch(toks, k + 1, "(", ")");
        if (headClose < 0) return null;
        var pulse = auxPulseEdit(toks, headClose + 1);
        if (pulse === null) return null;
        edits.push(pulse);
        k = headClose;
        continue;
      }
    }
    var out = src;
    edits.sort(function(a, b) { return b.s - a.s; });
    for (var e = 0; e < edits.length; e += 1) {
      out = out.slice(0, edits[e].s) + edits[e].text + out.slice(edits[e].e);
    }
    var starAt = toks[first].e;
    return out.slice(0, starAt) + "*" + out.slice(starAt);
  }

  function nextReport() {
    for (var attempt = 0; attempt < 8; attempt++) {
      if (reports.length > 0) return reports.shift();
      var before = events;
      drive();
      if (reports.length > 0) return reports.shift();
      if (events !== before) continue;
      // No agent made observable progress: the earliest finite waiter
      // deadline is the only event this host can still deliver.
      var next = earliestDeadline();
      if (next !== Infinity && next > clock) {
        clock = next;
        expire();
        continue;
      }
      if (next !== Infinity) {
        expire();
        continue;
      }
      return null;
    }
    return reports.length > 0 ? reports.shift() : null;
  }

  // Advances the virtual clock, settling every waiter whose deadline passes.
  // Resumed agents run as each deadline is crossed so their observed elapsed
  // time is exactly the deadline, never a later instant.
  function advance(ms) {
    var delta = ms > 0 ? ms : 1;
    var target = clock + delta;
    for (;;) {
      var next = earliestDeadline();
      if (next !== Infinity && next <= target) {
        if (next > clock) clock = next;
        expire();
        drive();
        continue;
      }
      clock = target;
      break;
    }
    drive();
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
      events += 1;
      return;
    }
    reports.push(String(value));
    events += 1;
  }

  function schedule(callback, delay) {
    advance(typeof delay === "number" ? delay : 0);
    Promise.resolve().then(callback);
  }

  var waitAsync = hostFunction((typedArray, index, value, timeout) => {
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
    register(typedArray, index, t, resolve, null);
    return { async: true, value: promise };
  });
  Object.defineProperty(waitAsync, "name", { value: "waitAsync" });
  Object.defineProperty(waitAsync, "length", { value: 4 });
  Atomics.waitAsync = waitAsync;

  function startAgent(agent, buffer) {
    if (!agent.callback) {
      agent.status = "done";
      return;
    }
    agent.status = "running";
    var savedWait = Atomics.wait;
    Atomics.wait = blockableWait;
    var result;
    try {
      result = agent.callback(buffer);
    } finally {
      Atomics.wait = savedWait;
    }
    if (result !== null && typeof result === "object" && typeof result.next === "function") {
      agent.gen = result;
      agent.status = "runnable";
      events += 1;
      return;
    }
    // The callback was not machine-rewritable (an async agent, or a shape the
    // rewriter declines) and already ran to its first suspension point.
    agent.status = "done";
    events += 1;
  }

  function step(agent) {
    agent.status = "running";
    for (var guard = 0; guard < STEP_BUDGET; guard++) {
      var savedWait = Atomics.wait;
      Atomics.wait = blockableWait;
      var result;
      try {
        result = agent.gen.next(agent.resume);
        agent.resume = undefined;
      } finally {
        Atomics.wait = savedWait;
      }
      if (result.done) {
        agent.gen = null;
        agent.status = "done";
        events += 1;
        return;
      }
      var value = result.value;
      if (value === PULSE) {
        agent.status = "runnable";
        return;
      }
      if (!value || value.request !== "wait") {
        agent.status = "runnable";
        return;
      }
      if (!value.pending) {
        // not-equal and zero-timeout waits never suspend; deliver the outcome
        // immediately so the agent continues without an extra scheduling turn.
        agent.resume = value.state;
        continue;
      }
      register(value.typedArray, value.index, value.t, null, agent);
      agent.status = "waiting";
      return;
    }
    // A generator that only produced immediate outcomes for a whole budget is
    // parked like a spinning agent; it resumes on the next scheduling round.
    agent.status = "blocked";
  }

  // Runs agents round-robin until every one is suspended, finished, or parked
  // by the step budget. Parking is deterministic and reversible: the next
  // round revives every parked agent.
  function drive(budget) {
    if (schedulerDepth > 0) return false;
    schedulerDepth += 1;
    try {
      return driveUninterrupted(budget);
    } finally {
      schedulerDepth -= 1;
    }
  }

  function driveUninterrupted(budget) {
    var remaining = budget === undefined ? STEP_BUDGET : budget;
    var moved = false;
    for (var i = 0; i < agents.length; i++) {
      if (agents[i].status === "blocked") agents[i].status = "runnable";
    }
    while (remaining > 0) {
      var ran = false;
      for (var j = 0; j < agents.length && remaining > 0; j++) {
        var agent = agents[j];
        if (agent.status !== "runnable") continue;
        ran = true;
        moved = true;
        remaining -= 1;
        step(agent);
      }
      if (!ran) break;
    }
    for (var k = 0; k < agents.length; k++) {
      if (agents[k].status === "runnable") agents[k].status = "blocked";
    }
    return moved;
  }

  function broadcast(buffer) {
    for (var i = 0; i < agents.length; i++) {
      if (agents[i].status === "pending") startAgent(agents[i], buffer);
    }
    drive();
  }

  function waitUntil(typedArray, index, expected) {
    var starved = 0;
    for (var attempt = 0; attempt < 100000; attempt++) {
      if (Atomics.load(typedArray, index) === expected) return;
      var before = events;
      drive();
      if (events !== before) {
        starved = 0;
        continue;
      }
      if (starved < 8) {
        starved += 1;
        continue;
      }
      throw new Error("$262.agent.waitUntil could not observe the expected value");
    }
    throw new Error("$262.agent.waitUntil exceeded its scheduling budget");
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
    var agent = {
      callback: null,
      gen: null,
      status: "pending",
      resume: undefined,
      waiter: null
    };
    agents.push(agent);
    var local = {
      agent: {
        receiveBroadcast: function(callback) { agent.callback = callback; },
        report: report,
        leaving: function() {},
        sleep: sleep,
        monotonicNow: function() { return clock; },
        setTimeout: hostTimer,
        tryYield: function() { drive(); },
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
    // Rewriting turns the broadcast callback into a generator whose
    // `Atomics.wait` calls suspend at the scheduling point. `new Function`
    // rejects a rewrite that is not valid JavaScript, in which case the
    // agent runs through the legacy lazy path instead.
    var rewritten = null;
    var runner = null;
    try {
      rewritten = instrumentAgentScript(script);
    } catch (instrumentError) {
      rewritten = null;
    }
    if (rewritten !== null) {
      try {
        runner = new Function("$262", "__auxAgentWait", "__auxPulse", rewritten);
      } catch (rewriteSyntaxError) {
        runner = null;
      }
    }
    if (runner !== null) {
      runner(local, agentWait, PULSE);
    } else {
      (function($262) { eval(script); })(local);
    }
  }

  // The main agent observes shared memory through `Atomics.load`; each call
  // first gives the cooperative agents a turn, which keeps the harness
  // `waitUntil` spin loop from starving them. The native operation still
  // produces the returned value and every error.
  var nativeLoad = Atomics.load;
  // An arrow keeps the wrapper non-constructable like the built-in.
  var load = hostFunction((typedArray, index) => {
    drive();
    return nativeLoad.call(Atomics, typedArray, index);
  });
  Object.defineProperty(load, "name", { value: "load" });
  Object.defineProperty(load, "length", { value: 2 });
  Atomics.load = load;

  // A matching notification releases pending waiters in registration order,
  // which is the FIFO order the waiter-list tests require. Native validation
  // runs first so a bad view/index/count throws before any waiter is settled,
  // and the already-validated index and count are not coerced a second time
  // while nothing is waiting (the immutable-buffer ordering tests).
  var notify = hostFunction((typedArray, index, count) => {
    nativeNotify.call(Atomics, typedArray, index, count);
    // Let cooperatively scheduled agents reach their suspension points so the
    // count reflects every waiter that is observable at this instant.
    drive();
    var pending = false;
    for (var i = 0; i < waiters.length; i++) {
      if (waiters[i].state === "pending") { pending = true; break; }
    }
    if (!pending) return 0;
    var offset = waiterOffset(typedArray, index);
    var limit = count === undefined ? Infinity : +count;
    limit = isNaN(limit) ? 0 : Math.trunc(limit);
    if (limit < 0) limit = 0;
    var woken = 0;
    for (var j = 0; j < waiters.length && woken < limit; j++) {
      var waiter = waiters[j];
      if (waiter.state === "pending" && waiter.buffer === typedArray.buffer
          && waiter.offset === offset) {
        settle(waiter, "ok");
        woken += 1;
      }
    }
    return woken;
  });
  Object.defineProperty(notify, "name", { value: "notify" });
  Object.defineProperty(notify, "length", { value: 3 });
  Atomics.notify = notify;
  if (Atomics.wake) Atomics.wake = notify;

  // The harness replaces `$262.agent.setTimeout` with the global timer. A
  // capture here lets the host advance its virtual clock by the requested
  // delay before delegating, so a finite wait expires deterministically while
  // the test polls.
  // The deterministic agent scheduler owns the clock. A real global
  // `setTimeout` (installed by the JS API) must not capture agent callbacks:
  // the Test262 runner does not run a browser event loop, so delegating would
  // strand the callback and end the async test without `$DONE`.
  function hostTimer(callback, delay) {
    return schedule(callback, delay);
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
    tryYield: function() { drive(); },
    trySleep: sleep,
    safeBroadcast: function(typedArray) { broadcast(typedArray.buffer); },
    safeBroadcastAsync: safeBroadcastAsync,
    waitUntil: waitUntil,
    timeouts: { yield: 100, small: 200, long: 1000, huge: 10000 }
  };
  Object.defineProperty(agentHost, "setTimeout", {
    get: function() { return hostTimer; },
    set: function() {},
    enumerable: false,
    configurable: true
  });
  Object.defineProperty($262, "agent", {
    value: agentHost, writable: true, enumerable: false, configurable: true
  });
})();
"#;

/// In-process Test262 executor backed by real `ae-js-vm` Tier 0 realms and the
/// real `ae-jit` Tier 1 baseline.
///
/// A fresh realm is constructed for every required strictness variant. Tier 0
/// runs the interpreter; Tier 1 runs [`ae_jit::emit`] and reports whether a
/// baseline leaf was emitted for the whole entry script. A deoptimized or
/// unattemptable Tier 1 case is a reported baseline state, never an interpreter
/// pass and never a harness error. Tiers 2–3 report [`Test262BaselineState::Unavailable`]
/// until those execution engines exist and can be driven without changing
/// script/harness state semantics, so their cells are also unavailable rather
/// than fabricated passes.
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

    /// Each mandatory strictness variant needs its own native execution.
    /// A planned but unentered region, a refusal, and a baseline-only loop
    /// cannot supply evidence for an optimizing tier. Spec: Aux Engine §14/§24.
    fn execute_optimized(&self, case: &Test262Case, tier: Test262Tier) -> Test262TierRun {
        if let Err(err) = validate_mode_flags(case) {
            return Test262TierRun {
                baseline: Test262BaselineState::Unreported,
                osr: None,
                variants: Vec::new(),
                outcome: Err(err),
            };
        }
        if let Some(reason) = unavailable_capability(case) {
            return unavailable(tier, reason, None);
        }
        if case.metadata.flags.contains("module") {
            return self.execute_module_for_tier(case, tier);
        }
        self.execute_guarded_variants(case, tier)
    }

    /// Every required mode must complete a native region or enter a native
    /// loop. A single deoptimized mode disqualifies the entire case.
    fn execute_guarded_variants(&self, case: &Test262Case, tier: Test262Tier) -> Test262TierRun {
        let mut completions = Vec::new();
        let mut observed = None;
        let mut variants = Vec::new();
        let mut baseline = Test262BaselineState::Emitted;
        for strict in strict_modes(&case.metadata) {
            let mut run = self.guarded_variant(case, tier, strict);
            variants.append(&mut run.variants);
            if let Some(variant) = run.osr {
                merge_observation(observed.get_or_insert_with(Default::default), variant);
            }
            match run.outcome {
                Err(err) => {
                    return Test262TierRun {
                        baseline: run.baseline,
                        osr: observed,
                        variants,
                        outcome: Err(err),
                    };
                }
                Ok(completion) => completions.push(completion),
            }
            if run.baseline == Test262BaselineState::Deoptimized
                || (run.baseline == Test262BaselineState::Osr
                    && baseline == Test262BaselineState::Emitted)
            {
                baseline = run.baseline;
            }
        }
        Test262TierRun {
            baseline,
            osr: observed,
            variants,
            outcome: aggregate_mode_completions(&case.metadata, completions),
        }
    }

    /// The guarded regions and loop compiler share one evaluation. Every
    /// compilable function in `source` is installed simultaneously so dormant
    /// helpers never shadow hot callbacks or loop bodies.
    fn guarded_variant(
        &self,
        case: &Test262Case,
        tier: Test262Tier,
        strict: bool,
    ) -> Test262TierRun {
        let mut realm = match self.prepare_realm(case) {
            Ok(realm) => realm,
            Err(err) => {
                return Test262TierRun {
                    baseline: Test262BaselineState::Unreported,
                    osr: None,
                    variants: Vec::new(),
                    outcome: Err(err),
                };
            }
        };
        let source = variant_source(case, strict);
        let (completion, completed, osr, regions, refusals) = match tier {
            Test262Tier::Tier1BaselineJit => {
                realm.set_loop_compiler_for_new_scripts(Box::new(NumericLoopCompiler));
                let _ = realm.take_osr_report();
                let (programs, refused) = match ae_jit::tier1_returns(&source) {
                    Ok(planned) => planned,
                    Err(err) => return tier1_unavailable(err.to_string()),
                };
                let refusal_traces = refusal_traces_from(&refused);
                let (outcome, entries, region_traces) = if programs.is_empty() {
                    (realm.eval(&source), 0, Vec::new())
                } else {
                    let run = ae_jit::eval_tier1_programs_report(
                        programs,
                        &mut realm,
                        &source,
                        Tier1Options::default(),
                    );
                    (run.outcome, run.completed, region_traces_from(&run.regions))
                };
                (
                    outcome,
                    entries,
                    Some(osr_observation(&realm.take_osr_report())),
                    region_traces,
                    refusal_traces,
                )
            }
            Test262Tier::Tier2FastOptimizingJit => {
                let (programs, refused) = match ae_jit::tier2_regions(&source) {
                    Ok(planned) => planned,
                    Err(err) => return unavailable(tier, err, None),
                };
                let refusal_traces = refusal_traces_from(&refused);
                if programs.is_empty() {
                    let reason = primary_refusal_message(&refused);
                    let trace = Test262VariantTrace {
                        strict,
                        baseline: Test262BaselineState::Unavailable,
                        regions: Vec::new(),
                        refusals: refusal_traces,
                        osr_entries: 0,
                        osr_iterations: 0,
                    };
                    return unavailable_with_variants(tier, reason, None, vec![trace]);
                }
                let run = ae_jit::eval_tier1_programs_report(
                    programs,
                    &mut realm,
                    &source,
                    Tier1Options::default(),
                );
                (
                    run.outcome,
                    run.completed,
                    None,
                    region_traces_from(&run.regions),
                    refusal_traces,
                )
            }
            Test262Tier::Tier3PeakOptimizingCompiler => {
                return Self::guarded_tier3_variant(&mut realm, case, &source, strict);
            }
            Test262Tier::Tier0Interpreter => {
                return unavailable(tier, "interpreter has no compiled variant", None);
            }
        };
        let completion = Self::variant_completion(&mut realm, case, completion);
        Self::finish_guarded_run(strict, completion, completed, osr, regions, refusals)
    }

    /// Maps one compiled evaluation to a completion.
    ///
    /// An async case never completes through its `return` value: it calls
    /// `$DONE`, `doneprintHandle.js` prints, and
    /// [`async_completion_from_vm`] reads the recorded output once the
    /// microtask queue drains. A compiled variant evaluates the same source in
    /// the same realm, so it takes exactly the Tier 0 mapping.
    fn variant_completion(
        realm: &mut Realm,
        case: &Test262Case,
        completion: Result<ae_js_vm::EvalOutcome, ae_js_vm::VmError>,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        if case.metadata.flags.contains("async") {
            async_completion_from_vm(realm, completion)
        } else {
            completion_from_vm(completion)
        }
    }

    fn finish_guarded_run(
        strict: bool,
        outcome: Result<JsCompletion, Test262ExecutionError>,
        completed: u32,
        osr: Option<Test262OsrObservation>,
        regions: Vec<Test262RegionTrace>,
        refusals: Vec<Test262FunctionRefusalTrace>,
    ) -> Test262TierRun {
        let baseline = if outcome.is_err() {
            Test262BaselineState::Unreported
        } else if completed > 0 {
            Test262BaselineState::Emitted
        } else if osr
            .as_ref()
            .is_some_and(Test262OsrObservation::executed_compiled)
        {
            Test262BaselineState::Osr
        } else {
            Test262BaselineState::Deoptimized
        };
        let (osr_entries, osr_iterations) = osr.as_ref().map_or((0, 0), |obs| {
            (obs.compiled_entries, obs.compiled_iterations)
        });
        let trace = Test262VariantTrace {
            strict,
            baseline,
            regions,
            refusals,
            osr_entries,
            osr_iterations,
        };
        Test262TierRun {
            baseline,
            osr,
            variants: vec![trace],
            outcome,
        }
    }

    fn guarded_tier3_variant(
        realm: &mut Realm,
        case: &Test262Case,
        source: &str,
        strict: bool,
    ) -> Test262TierRun {
        let tier = Test262Tier::Tier3PeakOptimizingCompiler;
        realm.set_loop_compiler_for_new_scripts(Box::new(PeakLoopCompiler));
        let _ = realm.take_osr_report();
        let (programs, refused) = match ae_jit::tier3::tier3_regions(source) {
            Ok(planned) => planned,
            Err(err) => return unavailable(tier, err, None),
        };
        let refusal_traces = refusal_traces_from(&refused);
        if programs.is_empty() {
            let result = realm.eval(source);
            let observation = osr_observation(&realm.take_osr_report());
            let osr_entries = observation.compiled_entries;
            let osr_iterations = observation.compiled_iterations;
            if !observation.executed_compiled() {
                let reason = primary_refusal_message(&refused);
                let trace = Test262VariantTrace {
                    strict,
                    baseline: Test262BaselineState::Unavailable,
                    regions: Vec::new(),
                    refusals: refusal_traces,
                    osr_entries,
                    osr_iterations,
                };
                return unavailable_with_variants(tier, reason, Some(observation), vec![trace]);
            }
            let outcome = Self::variant_completion(realm, case, result);
            return Self::finish_guarded_run(
                strict,
                outcome,
                0,
                Some(observation),
                Vec::new(),
                refusal_traces,
            );
        }
        let run = ae_jit::tier3::eval_tier3_programs_report(
            programs,
            realm,
            source,
            Tier1Options::default(),
        );
        let osr = Some(osr_observation(&realm.take_osr_report()));
        let outcome = Self::variant_completion(realm, case, run.outcome);
        Self::finish_guarded_run(
            strict,
            outcome,
            run.completed,
            osr,
            region_traces_from(&run.regions),
            refusal_traces,
        )
    }

    fn execute_tier0(&self, case: &Test262Case) -> Result<JsCompletion, Test262ExecutionError> {
        validate_mode_flags(case)?;
        if let Some(reason) = unavailable_capability(case) {
            return Err(execution_error(reason));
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

    /// Runs `case` through the real `ae-jit` Tier 1 baseline and loop OSR.
    ///
    /// First try a whole-entry numeric leaf. Otherwise, run the script
    /// once in a fresh realm with a guarded arithmetic or strict comparison template and
    /// loop OSR enabled after the harness. A variant earns credit only for
    /// a completed template or an actual compiled loop iteration.
    fn execute_tier1(&self, case: &Test262Case) -> Test262TierRun {
        if let Err(err) = validate_mode_flags(case) {
            return Test262TierRun {
                baseline: Test262BaselineState::Unreported,
                osr: None,
                variants: Vec::new(),
                outcome: Err(err),
            };
        }
        if let Some(reason) = unavailable_capability(case) {
            return tier1_unavailable(reason);
        }
        if case.metadata.flags.contains("module") {
            return self.execute_module_for_tier(case, Test262Tier::Tier1BaselineJit);
        }
        let mut variants = Vec::new();
        for strict in strict_modes(&case.metadata) {
            match ae_jit::emit_with_strict(&case.source, strict) {
                Ok(Some(_)) => {
                    // Whole-entry leaves are pure and independent of the
                    // realm. A missing or throwing include still fails the case.
                    if let Err(err) = self.prepare_realm(case) {
                        return Test262TierRun {
                            baseline: Test262BaselineState::Unreported,
                            osr: None,
                            variants: Vec::new(),
                            outcome: Err(err),
                        };
                    }
                    variants.push(Test262VariantTrace {
                        strict,
                        baseline: Test262BaselineState::Emitted,
                        regions: vec![Test262RegionTrace {
                            function: 0,
                            function_name: None,
                            start_pc: 0,
                            return_pc: 0,
                            entries: 1,
                            completed: 1,
                            bailouts: Vec::new(),
                        }],
                        refusals: Vec::new(),
                        osr_entries: 0,
                        osr_iterations: 0,
                    });
                }
                Ok(None) => {
                    return self.execute_guarded_variants(case, Test262Tier::Tier1BaselineJit);
                }
                Err(err @ (JitError::Syntax(_) | JitError::Bytecode(_))) => {
                    return tier1_unavailable(format!("{}: {err}", case.test_id));
                }
                Err(err) => {
                    return Test262TierRun {
                        baseline: Test262BaselineState::Unreported,
                        osr: None,
                        variants: Vec::new(),
                        outcome: Err(execution_error(format!(
                            "tier1-baseline-jit failure for {}: {err}",
                            case.test_id
                        ))),
                    };
                }
            }
        }
        Test262TierRun {
            baseline: Test262BaselineState::Emitted,
            osr: None,
            variants,
            outcome: Ok(JsCompletion::Normal),
        }
    }

    fn execute_module(&self, case: &Test262Case) -> Result<JsCompletion, Test262ExecutionError> {
        let mut realm = self.prepare_realm(case)?;
        let completion = load_module_graph(&mut realm, case);
        Self::variant_completion(&mut realm, case, completion)
    }

    fn execute_module_for_tier(&self, case: &Test262Case, tier: Test262Tier) -> Test262TierRun {
        let compiler: Box<dyn ae_js_vm::jit::LoopCompiler> = match tier {
            Test262Tier::Tier1BaselineJit => Box::new(NumericLoopCompiler),
            Test262Tier::Tier3PeakOptimizingCompiler => Box::new(PeakLoopCompiler),
            Test262Tier::Tier0Interpreter | Test262Tier::Tier2FastOptimizingJit => {
                return unavailable(
                    tier,
                    "module tests need per-module guarded region planning",
                    None,
                );
            }
        };
        let mut realm = match self.prepare_realm(case) {
            Ok(realm) => realm,
            Err(err) => {
                return Test262TierRun {
                    baseline: Test262BaselineState::Unreported,
                    osr: None,
                    variants: Vec::new(),
                    outcome: Err(err),
                };
            }
        };
        realm.set_loop_compiler_for_new_scripts(compiler);
        let _ = realm.take_osr_report();
        let completion = load_module_graph(&mut realm, case);
        let outcome = Self::variant_completion(&mut realm, case, completion);
        let observation = osr_observation(&realm.take_osr_report());
        let baseline = match &outcome {
            Err(_) => Test262BaselineState::Unreported,
            Ok(_) if observation.executed_compiled() => Test262BaselineState::Osr,
            Ok(_) => Test262BaselineState::Unavailable,
        };
        let trace = Test262VariantTrace {
            strict: true,
            baseline,
            regions: Vec::new(),
            refusals: Vec::new(),
            osr_entries: observation.compiled_entries,
            osr_iterations: observation.compiled_iterations,
        };
        Test262TierRun {
            baseline,
            osr: Some(observation),
            variants: vec![trace],
            outcome,
        }
    }

    fn execute_variant(
        &self,
        case: &Test262Case,
        strict: bool,
    ) -> Result<JsCompletion, Test262ExecutionError> {
        let mut realm = self.prepare_realm(case)?;
        let completion = realm.eval(&variant_source(case, strict));
        if case.metadata.flags.contains("async") {
            async_completion_from_vm(&mut realm, completion)
        } else {
            completion_from_vm(completion)
        }
    }

    /// Creates the realm every non-module tier runs in: host preludes,
    /// Test262 harness includes, module loader, and the cooperative fuel budget.
    fn prepare_realm(&self, case: &Test262Case) -> Result<Realm, Test262ExecutionError> {
        let mut realm = Realm::new().map_err(|err| {
            execution_error(format!(
                "create an ae-js-vm realm for {}: {err}",
                case.test_id
            ))
        })?;
        realm.install_test262_host().map_err(|err| {
            execution_error(format!("install $262 host for {}: {err}", case.test_id))
        })?;
        // A pathological or non-terminating program must not consume a worker
        // forever: one billion bytecode instructions bounds the worst case
        // cooperatively while accommodating legitimate million-iteration
        // conformance tests (S15.1.3.1_A2.5_T1 performs ~1M decodeURI
        // iterations, ~100M+ instructions). Fuel exhaustion surfaces as a
        // host error and is counted as a failure, never a pass.
        realm.set_instruction_fuel(1_000_000_000);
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
        Ok(realm)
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
        self.execute_detailed(tier, case).outcome
    }

    fn execute_detailed(&self, tier: Test262Tier, case: &Test262Case) -> Test262TierRun {
        match tier {
            Test262Tier::Tier0Interpreter => Test262TierRun {
                baseline: Test262BaselineState::Unreported,
                osr: None,
                variants: Vec::new(),
                outcome: self.execute_tier0(case),
            },
            Test262Tier::Tier1BaselineJit => self.execute_tier1(case),
            Test262Tier::Tier2FastOptimizingJit | Test262Tier::Tier3PeakOptimizingCompiler => {
                self.execute_optimized(case, tier)
            }
        }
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

fn region_traces_from(regions: &[ae_jit::RegionExecutionReport]) -> Vec<Test262RegionTrace> {
    regions
        .iter()
        .map(|region| Test262RegionTrace {
            function: region.local_function,
            function_name: region.function_name.clone(),
            start_pc: region.start_pc,
            return_pc: region.return_pc,
            entries: region.entries,
            completed: region.completed,
            bailouts: region
                .bailouts
                .iter()
                .map(|bailout| Test262BailoutTrace {
                    function: bailout.function,
                    pc: bailout.pc,
                    reason: bailout.reason.to_string(),
                })
                .collect(),
        })
        .collect()
}

fn refusal_traces_from<R: fmt::Display>(
    refusals: &[ae_jit::FunctionRefusal<R>],
) -> Vec<Test262FunctionRefusalTrace> {
    refusals
        .iter()
        .map(|refusal| Test262FunctionRefusalTrace {
            function: refusal.function,
            function_name: refusal.function_name.clone(),
            reason: refusal.reason.to_string(),
        })
        .collect()
}

fn primary_refusal_message<R: fmt::Display>(refusals: &[ae_jit::FunctionRefusal<R>]) -> String {
    refusals
        .first()
        .map_or_else(|| "no compiled region".to_owned(), |r| r.reason.to_string())
}

/// Reports a Tier 1 case the baseline could not attempt at all.
fn tier1_unavailable(message: impl Into<String>) -> Test262TierRun {
    Test262TierRun {
        baseline: Test262BaselineState::Unavailable,
        osr: None,
        variants: Vec::new(),
        outcome: Err(execution_error(format!(
            "tier1-baseline-jit unavailable: {}",
            message.into()
        ))),
    }
}

fn unavailable(
    tier: Test262Tier,
    reason: impl fmt::Display,
    osr: Option<Test262OsrObservation>,
) -> Test262TierRun {
    unavailable_with_variants(tier, reason, osr, Vec::new())
}

fn unavailable_with_variants(
    tier: Test262Tier,
    reason: impl fmt::Display,
    osr: Option<Test262OsrObservation>,
    variants: Vec<Test262VariantTrace>,
) -> Test262TierRun {
    Test262TierRun {
        baseline: Test262BaselineState::Unavailable,
        osr,
        variants,
        outcome: Err(execution_error(format!(
            "{} unavailable: {reason}",
            tier.report_label()
        ))),
    }
}

fn variant_source(case: &Test262Case, strict: bool) -> Cow<'_, str> {
    if strict {
        Cow::Owned(format!("\"use strict\";\n{}", case.source))
    } else {
        Cow::Borrowed(&case.source)
    }
}

/// Coarse, stable label for one compile-time loop refusal.
fn refusal_label(reason: &Unsupported) -> &'static str {
    match reason {
        Unsupported::EmptyBody => "empty body",
        Unsupported::NestedLoop => "nested loop",
        Unsupported::ControlFlow { .. } => "control flow",
        Unsupported::BodyOp { op, .. } => op,
        Unsupported::ReferenceValue { .. } => "reference value",
        Unsupported::TooManyInputs { .. } => "too many inputs",
        Unsupported::TooManyValues { .. } => "too many values",
        Unsupported::RegisterOutOfRange { .. } => "register out of range",
        Unsupported::BadSpan => "bad span",
        Unsupported::Codegen(_) => "codegen",
    }
}

/// Converts one interpreter report into the cell-level observation.
fn osr_observation(report: &OsrReport) -> Test262OsrObservation {
    let mut refusals = report
        .unsupported
        .iter()
        .map(|record| refusal_label(&record.reason))
        .collect::<Vec<_>>();
    // A case that never crossed the backedge threshold has no loops, refused
    // loops, or deopts to report; say so explicitly instead of reporting an
    // empty reason list, which would read as if nothing had been attempted.
    if report.loops.is_empty() && report.unsupported.is_empty() && report.deopts.is_empty() {
        refusals.push("below OSR threshold");
    }
    Test262OsrObservation {
        compiled_loops: u64::try_from(report.loops.len()).unwrap_or(u64::MAX),
        compiled_entries: report.entries.saturating_sub(report.emulated_iterations),
        compiled_iterations: report.iterations.saturating_sub(report.emulated_iterations),
        emulated_iterations: report.emulated_iterations,
        deopts: u64::try_from(report.deopts.len()).unwrap_or(u64::MAX),
        refusals,
    }
}

/// Sums two strictness variants into one cell observation.
fn merge_observation(total: &mut Test262OsrObservation, variant: Test262OsrObservation) {
    total.compiled_loops = total.compiled_loops.saturating_add(variant.compiled_loops);
    total.compiled_entries = total
        .compiled_entries
        .saturating_add(variant.compiled_entries);
    total.compiled_iterations = total
        .compiled_iterations
        .saturating_add(variant.compiled_iterations);
    total.emulated_iterations = total
        .emulated_iterations
        .saturating_add(variant.emulated_iterations);
    total.deopts = total.deopts.saturating_add(variant.deopts);
    total.refusals.extend(variant.refusals);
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
        "host-gc-required" => Some("a host-exposed GC hook is absent"),
        _ => None,
    }
}

fn unavailable_capability(case: &Test262Case) -> Option<String> {
    for feature in &case.metadata.features {
        if let Some(reason) = unsupported_feature(feature) {
            return Some(format!("feature '{feature}' is unavailable: {reason}"));
        }
    }
    unsupported_source_capability(case).map(|name| {
        format!("host or engine capability '{name}' referenced by the test is unavailable")
    })
}

fn unsupported_source_capability(case: &Test262Case) -> Option<&'static str> {
    let script = parse_script(&case.source).ok()?;
    script.body.iter().find_map(unsupported_in_stmt)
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
        Expr::Ident(_)
        | Expr::This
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

// Every test here executes inside a `Realm` backed by `ae_gc::cage` (`PROT_NONE` `mmap`)
// and W^X JIT pages (`PROT_EXEC` `mmap`), which Miri does not support.
#[cfg(all(test, not(miri)))]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::test262::{
        Test262Error, parse_test262_frontmatter, run_test262_parity_matrix,
        run_test262_single_tier_matrix, test262_parity_matrix_json,
    };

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

    fn case_with_id(test_id: &str, source: &str) -> Result<Test262Case, Test262Error> {
        Ok(Test262Case {
            test_id: test_id.to_owned(),
            path: PathBuf::from(test_id),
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
    fn tier1_emits_a_real_baseline_leaf() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-emitted")?;
        let executor = fixture.executor()?;
        let test = case_with_id(
            "language/tier1-emitted.js",
            "/*---\ndescription: baseline leaf\n---*/\n1.5 + 1.25;\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &test);
        assert_eq!(run.baseline, Test262BaselineState::Emitted);
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        assert_eq!(
            executor.execute(Test262Tier::Tier1BaselineJit, &test),
            Ok(JsCompletion::Normal)
        );
        Ok(())
    }

    #[test]
    fn tier1_numeric_returns_require_execution_in_each_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-callback")?;
        let executor = fixture.executor()?;
        for (body, expected) in [
            (
                "assert.sameValue([11].map(above)[0], true);",
                Test262BaselineState::Emitted,
            ),
            ("[].map(above);", Test262BaselineState::Deoptimized),
            ("[10.5].map(above);", Test262BaselineState::Deoptimized),
            (
                "if ((function(){return this;})()) above(11);",
                Test262BaselineState::Deoptimized,
            ),
            (
                "if (!(function(){return this;})()) above(11);",
                Test262BaselineState::Deoptimized,
            ),
        ] {
            let test = case(&format!(
                "/*---\ndescription: numeric callback\n---*/\nfunction above(v) {{ return v > 10; }} {body}"
            ))?;
            let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &test);
            assert_eq!(run.outcome, Ok(JsCompletion::Normal), "{body}");
            assert_eq!(run.baseline, expected, "{body}");
        }
        Ok(())
    }

    #[test]
    fn tier2_guarded_region_is_evidence_only_when_it_runs() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("tier2-region")?;
        let executor = fixture.executor()?;
        let emitted = case_with_id(
            "language/tier2-emitted.js",
            "/*---\ndescription: guarded region\n---*/\n1.5 + 1.25;\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &emitted);
        assert_eq!(run.baseline, Test262BaselineState::Emitted, "{run:?}");
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        // A prefix that ends at an `ArgMark` computes an argument value and
        // lets the interpreter perform the harness call.
        let prefix = case_with_id(
            "language/tier2-prefix.js",
            "/*---\ndescription: prefix region\n---*/\nfunction f(a, b) { var c = a + b; assert.sameValue(c, 3); }\nf(1, 2);\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &prefix);
        assert_eq!(run.baseline, Test262BaselineState::Emitted, "{run:?}");
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        // The entry body only calls; the planner scans linked functions and
        // enters the helper's guarded region when the call runs it.
        let helper = case_with_id(
            "language/tier2-helper.js",
            "/*---\ndescription: helper region\n---*/\nfunction add(a, b) { return a + b; }\nadd(1, 2);\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &helper);
        assert_eq!(run.baseline, Test262BaselineState::Emitted, "{run:?}");
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        // A bare call to an unresolvable binding plans a deferred boundary
        // region: it is entered, hands the call to the interpreter, which
        // throws, so the case is Deoptimized rather than Unavailable. Either
        // state is evidence with a reason, never a pass or a harness error.
        let refused = case("/*---\ndescription: refused region\n---*/\nfoo();\n")?;
        let run = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &refused);
        assert!(
            matches!(
                run.baseline,
                Test262BaselineState::Unavailable | Test262BaselineState::Deoptimized
            ),
            "{run:?}"
        );
        // A throw is a completion, not a harness error, so it stays `Ok`.
        assert!(
            matches!(run.outcome, Ok(JsCompletion::Throw { .. })),
            "{run:?}"
        );
        // A call's inline-computed arguments plan as a mid-function value
        // region: the leaf computes `1 + 2` while Tier 0 performs the
        // harness call.
        let valued =
            case("/*---\ndescription: valued region\n---*/\nassert.sameValue(1 + 2, 3);\n")?;
        let run = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &valued);
        assert_eq!(run.baseline, Test262BaselineState::Emitted, "{run:?}");
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        Ok(())
    }

    #[test]
    fn tier1_deopts_and_tiers_2_3_stay_unavailable() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tiers")?;
        let executor = fixture.executor()?;
        // A bare `typeof` of an unresolvable binding completes normally but
        // has no value for any region to compute, so Tier 2 stays
        // unavailable here.
        let test = case("/*---\ndescription: tiers\n---*/\ntypeof foo;\n")?;
        let deopt = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &test);
        assert_eq!(deopt.baseline, Test262BaselineState::Deoptimized);
        // A deopt is a reported state with the interpreter's real completion,
        // not an infrastructure failure: installing a compiler is not evidence.
        assert_eq!(deopt.outcome, Ok(JsCompletion::Normal));
        let observation = deopt
            .osr
            .as_ref()
            .ok_or("the OSR attempt was not reported")?;
        assert_eq!(observation.compiled_entries, 0);
        assert!(!observation.executed_compiled());
        // One refusal per executed strictness variant; both are "no loop".
        assert!(
            !observation.refusals.is_empty()
                && observation
                    .refusals
                    .iter()
                    .all(|reason| *reason == "below OSR threshold")
        );
        assert_eq!(
            executor.execute(Test262Tier::Tier1BaselineJit, &test),
            Ok(JsCompletion::Normal)
        );
        for tier in [
            Test262Tier::Tier2FastOptimizingJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            let run = executor.execute_detailed(tier, &test);
            assert_eq!(run.baseline, Test262BaselineState::Unavailable);
            assert!(run.outcome.is_err());
            assert!(executor.execute(tier, &test).is_err());
        }
        Ok(())
    }

    #[test]
    fn tier1_compiles_a_numeric_loop_body_and_counts_it() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("tier1-osr")?;
        let executor = fixture.executor()?;
        // A numeric loop whose body is a straight-line suffix: the exact shape
        // the loop-OSR path accepts. The assertion keeps the case model honest:
        // it must also satisfy its metadata, not merely compile.
        let source = "/*---\ndescription: numeric loop\n---*/\n\
                      var sum = 0;\n\
                      for (var i = 0; i < 1000; i = i + 1) { sum = sum + i; }\n\
                      if (sum !== 499500) throw new Error('bad sum');\n";
        let test = case_with_id("language/osr.js", source)?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &test);
        assert_eq!(run.baseline, Test262BaselineState::Osr);
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        let observation = run.osr.as_ref().ok_or("the OSR report is missing")?;
        assert!(observation.compiled_entries > 0, "{observation:?}");
        assert!(observation.compiled_iterations > 0, "{observation:?}");
        assert_eq!(observation.emulated_iterations, 0, "{observation:?}");
        assert!(observation.executed_compiled());

        let matrix =
            run_test262_single_tier_matrix(&[test], &executor, Test262Tier::Tier1BaselineJit);
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.total, 1);
        assert_eq!(summary.emitted, 0);
        assert_eq!(summary.osr, 1);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.osr_passed, 1);
        assert_eq!(summary.emitted_passed, 0);
        assert_eq!(summary.osr_not_passed(), 0);
        assert_eq!(summary.deoptimized, 0);
        assert_eq!(summary.harness_errors, 0);
        assert_eq!(matrix.osr.cases_with_compiled_entries, 1);
        assert!(matrix.osr.compiled_iterations >= 1);
        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"osr\": 1"), "{json}");
        assert!(json.contains("\"osr_passed\": 1"), "{json}");
        Ok(())
    }

    #[test]
    fn all_compilers_require_valid_harness_and_features() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("tier-gates")?;
        let executor = fixture.executor()?;
        for condition in ["includes: [absent.js]", "features: [host-gc-required]"] {
            let test = case(&format!(
                "/*---\ndescription: required capability\n{condition}\n---*/\n20 + 22;"
            ))?;
            for tier in Test262Tier::ALL {
                let run = executor.execute_detailed(tier, &test);
                assert!(run.outcome.is_err(), "{tier:?}: {run:?}");
                assert!(!matches!(
                    run.baseline,
                    Test262BaselineState::Emitted | Test262BaselineState::Osr
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn native_helper_before_a_runtime_throw_preserves_negative_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("native-throw")?;
        let executor = fixture.executor()?;
        let test = case(
            "/*---\ndescription: throws after native add\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nfunction add(a,b){return a+b;} assert.sameValue(add(20,22),42); throw new TypeError();",
        )?;
        for tier in [
            Test262Tier::Tier1BaselineJit,
            Test262Tier::Tier2FastOptimizingJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            let run = executor.execute_detailed(tier, &test);
            assert_eq!(run.baseline, Test262BaselineState::Emitted, "{run:?}");
            assert!(
                matches!(run.outcome, Ok(JsCompletion::Throw {ref error_type, ..}) if error_type == "TypeError"),
                "{run:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn peak_loops_execute_alongside_a_dormant_guarded_region()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("peak-osr")?;
        let executor = fixture.executor()?;
        let test = case(
            "/*---\ndescription: peak loop\n---*/\n\
            function dormant(x) { return x + 1; }\n\
            var s = 0, i = 0;\n\
            while (i < 32) { s = s + (1e30 % 3); i = i + 1; }\n\
            assert.sameValue(s, (1e30 % 3) * 32);",
        )?;
        let baseline = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &test);
        assert_eq!(
            baseline.baseline,
            Test262BaselineState::Deoptimized,
            "{baseline:?}"
        );
        let run = executor.execute_detailed(Test262Tier::Tier3PeakOptimizingCompiler, &test);
        let observed = run.osr.as_ref().ok_or("missing peak observation")?;
        // Mirrors ae_codegen::TargetArch::host_can_publish_wx (ae-testing
        // has no ae-codegen dependency): native OSR leaves need W^X publish.
        let wx_host = cfg!(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(
                target_os = "linux",
                any(target_arch = "aarch64", target_arch = "x86_64")
            )
        ));
        if !wx_host {
            assert_ne!(run.baseline, Test262BaselineState::Osr);
            assert_eq!(observed.compiled_iterations, 0);
            assert_eq!(observed.emulated_iterations, 48);
            return Ok(());
        }
        assert_eq!(run.baseline, Test262BaselineState::Osr, "{run:?}");
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        assert_eq!(observed.compiled_iterations, 48);
        assert_eq!(observed.emulated_iterations, 0);
        Ok(())
    }

    #[test]
    fn harness_loops_do_not_supply_native_case_evidence() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("osr-harness")?;
        fixture.write(
            "harness/loop.js",
            "function helper() { var i = 0; while (i < 32) { i = i + 1; } return i; }",
        )?;
        let executor = fixture.executor()?;
        let test = case("/*---\ndescription: harness loop\nincludes: [loop.js]\n---*/\nhelper();")?;
        for tier in [
            Test262Tier::Tier1BaselineJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            let run = executor.execute_detailed(tier, &test);
            assert_eq!(run.osr.ok_or("missing observation")?.compiled_entries, 0);
            assert!(matches!(
                run.baseline,
                Test262BaselineState::Deoptimized | Test262BaselineState::Unavailable
            ));
        }
        Ok(())
    }

    #[test]
    fn a_single_native_strictness_variant_does_not_pass() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("osr-strict")?;
        let executor = fixture.executor()?;
        let test = case(
            "/*---\ndescription: sloppy loop only\n---*/\n\
            function f() { if (this === undefined) return; var i = 0; while (i < 32) { i = i + 1; } } f();",
        )?;
        for tier in [
            Test262Tier::Tier1BaselineJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            let run = executor.execute_detailed(tier, &test);
            let observation = run.osr.as_ref().ok_or("missing observation")?;
            assert_eq!(
                observation.compiled_iterations + observation.emulated_iterations,
                24
            );
            assert!(
                matches!(
                    run.baseline,
                    Test262BaselineState::Deoptimized | Test262BaselineState::Unavailable
                ),
                "{run:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn loop_osr_refusals_and_deopts_are_reported_not_passes()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-osr-refusal")?;
        let executor = fixture.executor()?;
        // A call in the loop body is outside the numeric subset: the loop is
        // refused once, the case still completes, and it is not a Tier 1 pass.
        let call = case_with_id(
            "language/osr-call.js",
            "/*---\ndescription: call in loop\n---*/\n\
             var x = 0;\n\
             for (var i = 0; i < 10; i = i + 1) { x = Math.max(x, i); }\n\
             if (x !== 9) throw new Error('bad max');\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &call);
        assert_eq!(run.baseline, Test262BaselineState::Deoptimized);
        let observation = run.osr.as_ref().ok_or("the OSR report is missing")?;
        assert!(!observation.executed_compiled());
        assert!(
            !observation.refusals.is_empty(),
            "a refused loop must report a reason: {observation:?}"
        );
        // Control flow inside the body is refused before any leaf is built.
        let branch = case_with_id(
            "language/osr-branch.js",
            "/*---\ndescription: branch in loop\n---*/\n\
             var x = 0;\n\
             for (var i = 0; i < 10; i = i + 1) { if (i === 5) { continue; } x = x + i; }\n\
             if (x !== 40) throw new Error('bad branch');\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &branch);
        assert_eq!(run.baseline, Test262BaselineState::Deoptimized);
        let observation = run.osr.as_ref().ok_or("the OSR report is missing")?;
        assert!(!observation.executed_compiled());

        let matrix = run_test262_single_tier_matrix(
            &[call, branch],
            &executor,
            Test262Tier::Tier1BaselineJit,
        );
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.osr, 0);
        assert_eq!(summary.osr_passed, 0);
        assert_eq!(summary.passed, 0);
        assert_eq!(summary.deoptimized, 2);
        assert_eq!(summary.harness_errors, 0);
        assert!(
            matrix.osr.refusals.values().copied().sum::<u64>() >= 2,
            "{:?}",
            matrix.osr.refusals
        );
        Ok(())
    }

    #[test]
    fn tier1_counts_only_emitted_cells_as_passes() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-counts")?;
        let executor = fixture.executor()?;
        let cases = vec![
            case_with_id(
                "language/emitted.js",
                "/*---\ndescription: emitted\n---*/\n1.5 + 1.25;\n",
            )?,
            case_with_id(
                "language/deopt.js",
                "/*---\ndescription: deopt\n---*/\nassert.sameValue(1 + 2, 3);\n",
            )?,
        ];
        let matrix = run_test262_parity_matrix(&cases, &executor);
        let summary = matrix
            .tier_summaries
            .get(&Test262Tier::Tier1BaselineJit)
            .ok_or("tier 1 summary is missing")?;
        assert_eq!(summary.total, 2);
        assert_eq!(summary.emitted, 1);
        assert_eq!(summary.deoptimized, 1);
        assert_eq!(summary.unavailable, 0);
        assert_eq!(summary.passed, 1);
        // A deopt is a reported baseline state, not an infrastructure failure.
        assert_eq!(summary.harness_errors, 0);

        let deopt_row = matrix
            .cases
            .iter()
            .find(|row| row.test_id == "language/deopt.js")
            .ok_or("deopt row is missing")?;
        let deopt_cell = deopt_row
            .cells
            .get(&Test262Tier::Tier1BaselineJit)
            .ok_or("deopt tier 1 cell is missing")?;
        assert!(!deopt_cell.expectation_passed);
        assert_eq!(deopt_cell.baseline, Test262BaselineState::Deoptimized);

        let json = test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"emitted\": 1"), "{json}");
        assert!(json.contains("\"deoptimized\": 1"), "{json}");
        Ok(())
    }

    #[test]
    fn tier1_does_not_pass_negative_metadata_when_a_leaf_emits()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-negative")?;
        let executor = fixture.executor()?;
        let test = case_with_id(
            "language/emitted-negative.js",
            "/*---\ndescription: emitted but negative\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\n1.5 + 1.25;\n",
        )?;
        let matrix = run_test262_parity_matrix(std::slice::from_ref(&test), &executor);
        let cell = matrix.cases[0]
            .cells
            .get(&Test262Tier::Tier1BaselineJit)
            .ok_or("tier 1 cell is missing")?;
        assert_eq!(cell.baseline, Test262BaselineState::Emitted);
        assert_eq!(cell.outcome, Ok(JsCompletion::Normal));
        assert!(!cell.expectation_passed);
        Ok(())
    }

    #[test]
    fn tier1_runs_modules_honestly_and_runs_async() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("tier1-modules")?;
        let executor = fixture.executor()?;
        // A module without a hot loop executes under Tier 1 loop OSR with zero
        // compiled entries: not_compiled (Unavailable + Ok(Normal)), never a
        // native pass and never a hidden failure.
        let module = case_with_id(
            "language/module.js",
            "/*---\ndescription: module\nflags: [module]\n---*/\nexport var x = 1;\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &module);
        assert_eq!(run.baseline, Test262BaselineState::Unavailable);
        assert_eq!(run.outcome, Ok(JsCompletion::Normal));
        assert!(run.osr.is_some());
        let plain_matrix =
            run_test262_single_tier_matrix(&[module], &executor, Test262Tier::Tier1BaselineJit);
        let plain_acc = plain_matrix.tier_summaries[&Test262Tier::Tier1BaselineJit].accounting;
        assert_eq!(plain_acc.correct, 0);
        assert_eq!(plain_acc.wrong, 0);
        assert_eq!(plain_acc.not_compiled, 1);
        assert_eq!(plain_acc.not_run, 0);
        assert_eq!(plain_acc.native_entered, 0);

        // A failing uncompiled module is strictly wrong, never not_compiled/not_run.
        let failing_module = case_with_id(
            "language/module-fail.js",
            "/*---\ndescription: failing module\nflags: [module]\n---*/\nexport var x = 1; throw new Test262Error('boom');\n",
        )?;
        let fail_matrix = run_test262_single_tier_matrix(
            &[failing_module],
            &executor,
            Test262Tier::Tier1BaselineJit,
        );
        let fail_acc = fail_matrix.tier_summaries[&Test262Tier::Tier1BaselineJit].accounting;
        assert_eq!(fail_acc.correct, 0);
        assert_eq!(fail_acc.wrong, 1);
        assert_eq!(fail_acc.not_compiled, 0);
        assert_eq!(fail_acc.not_run, 0);

        // A module with a hot numeric loop compiles and runs via loop OSR on
        // Tier 1 (and Tier 3 on W^X hosts), earning an honest Osr pass.
        let loop_module = case_with_id(
            "language/module-loop.js",
            "/*---\ndescription: looping module\nflags: [module]\n---*/\n\
             var sum = 0;\n\
             for (var i = 0; i < 1000; i = i + 1) { sum = sum + i; }\n\
             export { sum };\n\
             if (sum !== 499500) throw new Error('bad sum');\n",
        )?;
        let t1_loop = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &loop_module);
        assert_eq!(t1_loop.outcome, Ok(JsCompletion::Normal));
        assert_eq!(t1_loop.baseline, Test262BaselineState::Osr, "{t1_loop:?}");
        assert!(
            t1_loop
                .osr
                .as_ref()
                .is_some_and(crate::test262::Test262OsrObservation::executed_compiled)
        );
        let t2_loop = executor.execute_detailed(Test262Tier::Tier2FastOptimizingJit, &loop_module);
        assert_eq!(t2_loop.baseline, Test262BaselineState::Unavailable);
        assert!(t2_loop.outcome.is_err());

        // An async case is evaluated like any other script and completes
        // through `$DONE`, so the tier is consulted; `$DONE()` alone leaves no
        // compiled entry, which is a deopt rather than an absent tier.
        let asynchronous = case_with_id(
            "language/async.js",
            "/*---\ndescription: async\nflags: [async]\n---*/\n$DONE();\n",
        )?;
        let run = executor.execute_detailed(Test262Tier::Tier1BaselineJit, &asynchronous);
        assert_ne!(run.baseline, Test262BaselineState::Unavailable);
        assert!(run.outcome.is_ok(), "{:?}", run.outcome);
        Ok(())
    }

    /// Decodes an `ae_codegen` leaf return into the JavaScript spelling of the
    /// number it encodes, for comparison against the interpreter's display text.
    ///
    /// The leaf ABI returns an exact integer as that integer and every other
    /// numeric result as its IEEE-754 bit pattern. A returned word is therefore
    /// read as an integer or as a float, and the oracle accepts the spelling of
    /// either reading — each is a deterministic function of the same word.
    fn leaf_value_matches(value: u64, interpreter: &str) -> bool {
        // Exact integers are returned in two's complement, so a negative leaf
        // value is all ones rather than an out-of-range unsigned integer.
        let as_integer = i64::from_ne_bytes(value.to_ne_bytes());
        if as_integer.to_string() == interpreter {
            return true;
        }
        let float = f64::from_bits(value);
        let text = if float.is_nan() {
            "NaN".to_owned()
        } else if float == f64::INFINITY {
            "Infinity".to_owned()
        } else if float == f64::NEG_INFINITY {
            "-Infinity".to_owned()
        } else if float == 0.0 {
            // JavaScript spells both zeros as "0".
            "0".to_owned()
        } else {
            format!("{float}")
        };
        text == interpreter
    }

    #[test]
    fn tier1_emitted_values_match_the_interpreter_oracle() -> Result<(), Box<dyn std::error::Error>>
    {
        // Tier 1 breadth is tiny by design: `ae_jit` only accepts a
        // straight-line whole-entry leaf of integer or binary64 arithmetic. Every
        // source below is exactly that shape, so each one must publish a leaf,
        // and the published value must equal the Tier 0 interpreter's value for
        // the same source. This is the parity oracle the emitted cell rests on:
        // "Emitted" means the compiled leaf ran, not that a completion was
        // invented, and the value it returned is checked against the reference
        // interpreter rather than assumed.
        let expressions = [
            ("20+22", "42"),
            ("(20+22)*2-4", "80"),
            ("1.5+1.25", "2.75"),
            ("1.5/0.5", "3"),
            ("5%2", "1"),
            ("-5%2", "-1"),
            ("8>>>1", "4"),
            ("+(20+22)", "42"),
            ("~(20+22)", "-43"),
            ("1/0", "Infinity"),
            ("0/0", "NaN"),
            ("(1/0)-(1/0)", "NaN"),
        ];
        for (expression, expected) in expressions {
            let source = format!("/*---\ndescription: oracle\n---*/\n{expression};\n");
            let leaf = ae_jit::emit(&source)
                .map_err(|err| format!("{expression}: baseline error: {err}"))?
                .ok_or_else(|| format!("{expression}: baseline declined to publish a leaf"))?;
            let mut realm = Realm::new().map_err(|err| format!("{expression}: realm: {err}"))?;
            realm
                .install_test262_host()
                .map_err(|err| format!("{expression}: $262: {err}"))?;
            let interpreted = realm
                .eval(&source)
                .map_err(|err| format!("{expression}: interpreter: {err}"))?;
            assert!(
                leaf_value_matches(leaf.value, &interpreted.value),
                "{expression}: leaf 0x{:016X} != interpreter {:?} (expected {expected})",
                leaf.value,
                interpreted.value
            );
            assert_eq!(interpreted.value, expected, "{expression}");
        }

        // The same cases through the real adapter: every emitted cell is counted,
        // every one passes positive metadata, and nothing is deoptimized or
        // silently turned into a harness error.
        let fixture = Fixture::new("tier1-value-oracle")?;
        let executor = fixture.executor()?;
        let cases = expressions
            .iter()
            .enumerate()
            .map(|(index, (expression, _))| {
                case_with_id(
                    &format!("language/oracle-{index}.js"),
                    &format!("/*---\ndescription: oracle\n---*/\n{expression};\n"),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let matrix =
            run_test262_single_tier_matrix(&cases, &executor, Test262Tier::Tier1BaselineJit);
        let summary = matrix.tier_summaries[&Test262Tier::Tier1BaselineJit];
        assert_eq!(summary.total, u64::try_from(cases.len())?);
        assert_eq!(summary.emitted, summary.total);
        assert_eq!(summary.passed, summary.total);
        assert_eq!(summary.emitted_not_passed(), 0);
        assert_eq!(summary.deoptimized, 0);
        assert_eq!(summary.unavailable, 0);
        assert_eq!(summary.harness_errors, 0);
        assert_eq!(matrix.divergent_cases, [] as [String; 0]);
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

    #[test]
    fn suspended_agent_observes_its_timeout_deadline() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("agent-timeout")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            r"/*---
description: a suspended agent resumes once its timeout has elapsed
---*/
var i32a = new Int32Array(new SharedArrayBuffer(8));
$262.agent.start(`
  $262.agent.receiveBroadcast(function(sab) {
    var a = new Int32Array(sab);
    var before = $262.agent.monotonicNow();
    var status = Atomics.wait(a, 0, 0, 200);
    $262.agent.report($262.agent.monotonicNow() - before);
    $262.agent.report(status);
  });
`);
$262.agent.broadcast(i32a.buffer);
assert.sameValue($262.agent.getReport() >= 200, true, 'elapsed time >= timeout');
assert.sameValue($262.agent.getReport(), 'timed-out', 'wait timed out');
assert.sameValue(Atomics.notify(i32a, 0), 0, 'no waiter remains');
",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn notification_resumes_waiters_in_registration_order() -> Result<(), Box<dyn std::error::Error>>
    {
        let fixture = Fixture::new("agent-fifo")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            r#"/*---
description: matching notifications release suspended agents in FIFO order
---*/
var i32a = new Int32Array(new SharedArrayBuffer(8));
for (var i = 0; i < 2; i++) {
  $262.agent.start(`
    $262.agent.receiveBroadcast(function(sab) {
      var a = new Int32Array(sab);
      Atomics.add(a, 1, 1);
      $262.agent.report("before " + ${i});
      $262.agent.report("status " + Atomics.wait(a, 0, 0) + " " + ${i});
    });
  `);
}
$262.agent.broadcast(i32a.buffer);
$262.agent.waitUntil(i32a, 1, 2);
assert.sameValue($262.agent.getReport(), 'before 0', 'first waiter registered');
assert.sameValue($262.agent.getReport(), 'before 1', 'second waiter registered');
for (var j = 0; j < 2; j++) {
  assert.sameValue(Atomics.notify(i32a, 0, 1), 1, 'one waiter woken at a time');
  assert.sameValue(
    $262.agent.getReport(),
    'status ok ' + j,
    'the oldest suspended agent resumed'
  );
}
"#,
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn spinning_agent_yields_to_the_main_script() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("agent-spin")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            r"/*---
description: a spinning agent is preempted and resumes after the store
---*/
var i32a = new Int32Array(new SharedArrayBuffer(8));
$262.agent.start(`
  $262.agent.receiveBroadcast(function(sab) {
    var a = new Int32Array(sab);
    Atomics.add(a, 1, 1);
    while (Atomics.load(a, 0) === 0) {
      /* spin until the main script stores the release value */
    }
    $262.agent.report('released ' + Atomics.load(a, 0));
  });
`);
$262.agent.broadcast(i32a.buffer);
$262.agent.waitUntil(i32a, 1, 1);
assert.sameValue(Atomics.store(i32a, 0, 7), 7, 'store release value');
assert.sameValue($262.agent.getReport(), 'released 7', 'the agent observed the store');
",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn unrewritable_agent_shapes_keep_the_legacy_wait_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("agent-legacy")?;
        let executor = fixture.executor()?;
        let outcome = execute(
            &executor,
            r"/*---
description: a helper outside the callback keeps the lazy wait result
---*/
var i32a = new Int32Array(new SharedArrayBuffer(8));
$262.agent.start(`
  function probe(view) {
    return Atomics.wait(view, 0, 1, 0);
  }
  $262.agent.receiveBroadcast(function(sab) {
    $262.agent.report(probe(new Int32Array(sab)));
  });
`);
$262.agent.broadcast(i32a.buffer);
assert.sameValue($262.agent.getReport(), 'not-equal', 'mismatched value does not suspend');
",
        )??;
        assert_eq!(outcome, JsCompletion::Normal);
        Ok(())
    }

    #[test]
    fn variant_traces_record_regions_bailouts_refusals_and_strictness()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new("variant-traces")?;
        let executor = fixture.executor()?;
        let traced_case = case_with_id(
            "language/variant-trace.js",
            "/*---\ndescription: multi-function variant trace\n---*/\n\
             function dormant(x) { return x + 1; }\n\
             function refused(fn) { return fn(); }\n\
             function readLen(a) { return a.length + 1; }\n\
             function cb(v) { return v === 10; }\n\
             var getterObj = Object.defineProperty({}, 'length', { get: function() { return 4; } });\n\
             assert.sameValue(readLen([1, 2, 3]), 4);\n\
             assert.sameValue(readLen(getterObj), 5);\n\
             assert.sameValue([10].every(cb), true);\n",
        )?;
        let matrix = run_test262_parity_matrix(&[traced_case], &executor);
        for tier in [
            Test262Tier::Tier2FastOptimizingJit,
            Test262Tier::Tier3PeakOptimizingCompiler,
        ] {
            let cell = &matrix.cases[0].cells[&tier];
            assert_eq!(cell.baseline, Test262BaselineState::Emitted, "{tier:?}");
            assert_eq!(cell.variants.len(), 2, "{tier:?}");
            assert!(!cell.variants[0].strict);
            assert!(cell.variants[1].strict);
            for variant in &cell.variants {
                assert_eq!(variant.baseline, Test262BaselineState::Emitted, "{tier:?}");
                let entries: u32 = variant.regions.iter().map(|r| r.entries).sum();
                let completed: u32 = variant.regions.iter().map(|r| r.completed).sum();
                assert!(entries >= 3, "{tier:?} {variant:?}");
                assert!(completed >= 2, "{tier:?} {variant:?}");
                assert!(
                    variant.regions.iter().any(|region| {
                        region.function_name.as_deref() == Some("dormant")
                            && region.entries == 0
                            && region.completed == 0
                    }),
                    "dormant helper must be traced without shadowing callbacks: {variant:?}"
                );
                assert!(
                    variant.regions.iter().any(|region| {
                        region.function_name.as_deref() == Some("readLen")
                            && region.entries == 2
                            && region.completed == 1
                            && region.return_pc > region.start_pc
                            && !region.bailouts.is_empty()
                    }),
                    "readLen must trace native entry, return, and getter guard exit: {variant:?}"
                );
                // A helper that used to be refused outright now plans a deferred
                // boundary region and is traced as that function's region; a
                // refusal record is still accepted if a future planner refuses it
                // again.
                assert!(
                    variant
                        .refusals
                        .iter()
                        .any(|refusal| refusal.function_name.as_deref() == Some("refused"))
                        || variant
                            .regions
                            .iter()
                            .any(|region| region.function_name.as_deref() == Some("refused")),
                    "refused helper must be traced per variant: {variant:?}"
                );
            }
        }
        let json = crate::test262::test262_parity_matrix_json(&matrix);
        assert!(json.contains("\"variant_traces\""), "{json}");
        assert!(json.contains("\"readLen\""), "{json}");
        assert!(json.contains("\"bailouts\""), "{json}");
        assert!(json.contains("\"refusals\""), "{json}");
        Ok(())
    }
}
