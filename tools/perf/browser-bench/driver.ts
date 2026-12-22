// Chrome (default flags, fresh profile) and Aux drivers for Speedometer 3.x,
// JetStream 3.x, and MotionMark 1.3.x. Reuses `resolveChromeBinary` from
// `tools/perf/replay-chrome.ts`.

import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  asNumber,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
  tagOf,
  type JsonObject,
} from "../../compat/json-schema.ts";
import { resolveChromeBinary, type ChromeLocation } from "../replay-chrome.ts";
import type { BenchPin, SuiteName } from "./stats.ts";

export { resolveChromeBinary, type ChromeLocation };

export interface SuiteRunResult {
  engine: "chrome" | "aux";
  ok: boolean;
  score: number | null;
  unit: string;
  firstError: string | null;
  elapsedMs: number;
  details: JsonObject | null;
  flags: string[];
}

export const CHROME_BENCH_FLAGS = [
  "--headless=new",
  "--no-first-run",
  "--no-default-browser-check",
  "--disable-background-networking",
  "--disable-component-update",
  "--disable-sync",
  "--metrics-recording-only",
  "--mute-audio",
  "--window-size=1280,800",
  "--remote-debugging-port=0",
];

interface PendingCall {
  resolve: (result: JsonObject) => void;
  reject: (error: Error) => void;
}

class BenchCdp {
  private readonly socket: WebSocket;
  private readonly pending = new Map<number, PendingCall>();
  private readonly errors: string[] = [];
  private nextId = 1;
  private open = true;

  private constructor(socket: WebSocket) {
    this.socket = socket;
    socket.addEventListener("close", () => this.disconnect("CDP disconnected"));
    socket.addEventListener("error", () => this.disconnect("CDP socket error"));
    socket.addEventListener("message", (event) => {
      const parsed = asObject(parseJsonValue(String(event.data), "cdp"), "cdp");
      if (parsed.id !== undefined && parsed.id !== null) {
        const entry = this.pending.get(asNumber(parsed.id, "cdp.id"));
        if (!entry) return;
        this.pending.delete(asNumber(parsed.id, "cdp.id"));
        if (parsed.error !== undefined && parsed.error !== null) {
          const errObj = asObject(parsed.error, "cdp.error");
          entry.reject(new Error(optionalString(errObj, "message", "CDP call failed")));
        } else {
          entry.resolve(parsed.result ? asObject(parsed.result, "cdp.result") : {});
        }
        return;
      }
      const method = parsed.method ? asString(parsed.method, "cdp.method") : "";
      if (method === "Runtime.exceptionThrown" && parsed.params) {
        const params = asObject(parsed.params, "params");
        const detail = params.exceptionDetails ? asObject(params.exceptionDetails, "detail") : {};
        const text = optionalString(detail, "text", "uncaught JS exception");
        const desc = detail.exception
          ? optionalString(asObject(detail.exception, "exception"), "description", "")
          : "";
        this.errors.push(desc ? `${text}: ${desc.split("\n")[0]}` : text);
      } else if (method === "Page.javascriptDialogOpening" && parsed.params) {
        const params = asObject(parsed.params, "params");
        const message = optionalString(params, "message", "unexpected JavaScript dialog");
        this.errors.push(`dialog: ${message}`);
        void this.call("Page.handleJavaScriptDialog", { accept: false }, 5_000).catch(() => {});
      } else if (method === "Runtime.consoleAPICalled" && parsed.params) {
        const params = asObject(parsed.params, "params");
        if (params.type === "error" && Array.isArray(params.args)) {
          const parts = params.args.map((arg) => {
            const obj = asObject(arg, "arg");
            return optionalString(obj, "value", optionalString(obj, "description", ""));
          });
          const message = parts.filter(Boolean).join(" ");
          if (message) this.errors.push(message);
        }
      }
    });
  }

  static connect(wsUrl: string): Promise<BenchCdp> {
    return new Promise((resolveConn, rejectConn) => {
      const socket = new WebSocket(wsUrl);
      const timer = setTimeout(() => {
        socket.close();
        rejectConn(new Error(`timed out connecting to ${wsUrl}`));
      }, 15_000);
      socket.addEventListener("open", () => {
        clearTimeout(timer);
        resolveConn(new BenchCdp(socket));
      });
      socket.addEventListener("error", () => {
        clearTimeout(timer);
        rejectConn(new Error(`WebSocket error connecting to ${wsUrl}`));
      });
    });
  }

  firstError(): string | null {
    return this.errors.length > 0 ? this.errors[0] : null;
  }

  call(method: string, params: JsonObject, timeoutMs = 30_000): Promise<JsonObject> {
    if (!this.open) return Promise.reject(new Error("CDP closed"));
    const id = this.nextId++;
    return new Promise((resolveCall, rejectCall) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectCall(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (result) => {
          clearTimeout(timer);
          resolveCall(result);
        },
        reject: (error) => {
          clearTimeout(timer);
          rejectCall(error);
        },
      });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }

  close(): void {
    this.open = false;
    for (const entry of this.pending.values()) entry.reject(new Error("CDP closed"));
    this.pending.clear();
    try {
      this.socket.close();
    } catch {
      // Already closed.
    }
  }

  private disconnect(reason: string): void {
    if (!this.open) return;
    this.open = false;
    for (const entry of this.pending.values()) entry.reject(new Error(reason));
    this.pending.clear();
  }
}

export function buildSuiteUrl(baseUrl: string, pin: BenchPin, extraQuery: string): string {
  const path = pin.entry.startsWith("/") ? pin.entry : `/${pin.entry}`;
  const url = new URL(`${baseUrl}${path}`);
  if (pin.name === "speedometer" || pin.name === "jetstream") {
    url.searchParams.set("startAutomatically", "true");
  }
  if (extraQuery.length > 0) {
    const extra = new URLSearchParams(extraQuery);
    for (const [key, value] of extra.entries()) {
      url.searchParams.set(key, value);
    }
  }
  return url.toString();
}

export function pollExpressionFor(suite: SuiteName): string {
  if (suite === "speedometer") {
    return `(() => {
      const c = globalThis.benchmarkClient;
      if (!c || !c._hasResults) return null;
      const summary = document.getElementById("summary");
      const scoreText = (document.getElementById("result-number")?.textContent ?? "").trim();
      const valid = summary?.className === "valid" && Number.isFinite(Number(scoreText)) && Number(scoreText) > 0;
      return JSON.stringify({
        ok: valid,
        score: valid ? Number(scoreText) : null,
        unit: "runs/min",
        error: valid ? null : ("Speedometer invalid result: " + (scoreText || "empty")),
        confidence: (document.getElementById("confidence-number")?.textContent ?? "").trim()
      });
    })()`;
  }
  if (suite === "jetstream") {
    return `(() => {
      const status = document.getElementById("status");
      if (status && status.classList.contains("error")) {
        return JSON.stringify({
          ok: false,
          score: null,
          unit: "score",
          error: (status.textContent ?? "JetStream load error").trim().slice(0, 300)
        });
      }
      const js = globalThis.JetStream;
      if (!js || !js.isDone) return null;
      const scoreText = (document.querySelector("#result-summary .score")?.textContent ?? "").trim();
      const score = Number(scoreText);
      const valid = Number.isFinite(score) && score > 0;
      return JSON.stringify({
        ok: valid,
        score: valid ? score : null,
        unit: "score",
        error: valid ? null : ("JetStream invalid score: " + (scoreText || "empty")),
        results: typeof js.resultsObject === "function" ? js.resultsObject() : null
      });
    })()`;
  }
  return `(() => {
    const panel = document.getElementById("results");
    if (!panel?.classList.contains("selected")) return null;
    const res = globalThis.benchmarkRunnerClient?.results;
    if (!res || !Number.isFinite(res.score)) return null;
    const valid = res.score > 0;
    return JSON.stringify({
      ok: valid,
      score: valid ? res.score : null,
      unit: "score",
      error: valid ? null : ("MotionMark invalid score: " + String(res.score)),
      scoreLowerBound: res.scoreLowerBound ?? null,
      scoreUpperBound: res.scoreUpperBound ?? null,
      version: res.version ?? null
    });
  })()`;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolveDelay) => setTimeout(resolveDelay, ms));
}

async function waitForMotionMarkStart(page: BenchCdp, deadline: number): Promise<boolean> {
  if (Date.now() >= deadline) return false;
  const res = await page.call("Runtime.evaluate", {
    expression: `(() => {
      if (typeof globalThis.benchmarkController?.startBenchmark === "function") {
        globalThis.benchmarkController.startBenchmark();
        return true;
      }
      return false;
    })()`,
    returnByValue: true,
  });
  const val = res.result ? asObject(res.result, "eval").value : false;
  if (val === true) return true;
  await delay(200);
  return waitForMotionMarkStart(page, deadline);
}

async function pollSuiteResult(
  page: BenchCdp,
  expr: string,
  started: number,
  deadline: number,
  unit: string,
  flags: string[],
): Promise<SuiteRunResult> {
  const remaining = deadline - Date.now();
  if (remaining <= 0) {
    return {
      engine: "chrome",
      ok: false,
      score: null,
      unit,
      firstError: page.firstError() ?? `timed out after ${deadline - started}ms`,
      elapsedMs: Date.now() - started,
      details: null,
      flags,
    };
  }
  // Allow a busy renderer main thread up to the remaining suite budget to answer.
  if (page.firstError()?.startsWith("dialog: ")) {
    return {
      engine: "chrome",
      ok: false,
      score: null,
      unit,
      firstError: page.firstError(),
      elapsedMs: Date.now() - started,
      details: null,
      flags,
    };
  }
  const evalReply = await page.call(
    "Runtime.evaluate",
    { expression: expr, returnByValue: true },
    Math.max(15_000, remaining),
  );
  const raw = evalReply.result ? asObject(evalReply.result, "eval").value : null;
  if (tagOf(raw) === "[object String]") {
    const parsed = asObject(parseJsonValue(asString(raw, "bench-result-json"), "bench-result"), "bench-result");
    const ok = parsed.ok === true;
    const score = tagOf(parsed.score) === "[object Number]" ? asNumber(parsed.score, "bench.score") : null;
    const err = tagOf(parsed.error) === "[object String]" ? asString(parsed.error, "bench.error") : page.firstError();
    return {
      engine: "chrome",
      ok,
      score,
      unit: optionalString(parsed, "unit", unit),
      firstError: ok ? null : (err ?? "benchmark finished without valid score"),
      elapsedMs: Date.now() - started,
      details: parsed,
      flags,
    };
  }
  await delay(1_000);
  return pollSuiteResult(page, expr, started, deadline, unit, flags);
}

export async function runChromeSuite(
  chromeBinary: string,
  pin: BenchPin,
  url: string,
  timeoutMs: number,
  extraFlags: string[] = [],
): Promise<SuiteRunResult> {
  const profileDir = mkdtempSync(join(tmpdir(), "aux-bench-chrome-"));
  const flags = [...CHROME_BENCH_FLAGS, ...extraFlags, `--user-data-dir=${profileDir}`, "about:blank"];
  const started = Date.now();
  const child = spawn(chromeBinary, flags, { stdio: ["pipe", "pipe", "pipe"] });
  let stderrTail = "";
  let browser: BenchCdp | null = null;
  let page: BenchCdp | null = null;
  let targetId = "";
  try {
    const wsUrl = await new Promise<string>((resolveWs, rejectWs) => {
      const timer = setTimeout(() => {
        rejectWs(new Error(`Chrome did not expose DevTools: ${stderrTail.slice(-300)}`));
      }, 20_000);
      child.stderr.on("data", (chunk: Buffer) => {
        stderrTail = (stderrTail + chunk.toString("utf8")).slice(-2048);
        const match = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderrTail);
        if (match) {
          clearTimeout(timer);
          resolveWs(match[1]);
        }
      });
      child.once("exit", (code, signal) => {
        clearTimeout(timer);
        rejectWs(
          new Error(`Chrome exited early (code=${String(code)}, signal=${String(signal)}): ${stderrTail.slice(-300)}`),
        );
      });
    });

    browser = await BenchCdp.connect(wsUrl);
    const created = await browser.call("Target.createTarget", { url: "about:blank" });
    targetId = asString(created.targetId, "targetId");
    const pageWs = `${wsUrl.replace(/\/devtools\/browser\/.*$/, "")}/devtools/page/${targetId}`;
    page = await BenchCdp.connect(pageWs);
    await page.call("Page.enable", {});
    await page.call("Runtime.enable", {});
    await page.call("Page.bringToFront", {});
    await page.call("Page.navigate", { url });

    if (pin.name === "motionmark") {
      const startedSuite = await waitForMotionMarkStart(page, Date.now() + 30_000);
      if (!startedSuite) {
        return {
          engine: "chrome",
          ok: false,
          score: null,
          unit: "score",
          firstError: page.firstError() ?? "MotionMark startBenchmark() did not become available within 30s",
          elapsedMs: Date.now() - started,
          details: null,
          flags: [...CHROME_BENCH_FLAGS, ...extraFlags],
        };
      }
    }

    const expr = pollExpressionFor(pin.name);
    const unit = pin.name === "speedometer" ? "runs/min" : "score";
    return await pollSuiteResult(page, expr, started, started + timeoutMs, unit, [
      ...CHROME_BENCH_FLAGS,
      ...extraFlags,
    ]);
  } catch (error) {
    const baseMsg = error instanceof Error ? error.message : String(error);
    const tail = stderrTail.trim();
    return {
      engine: "chrome",
      ok: false,
      score: null,
      unit: pin.name === "speedometer" ? "runs/min" : "score",
      firstError: tail.length > 0 && !baseMsg.includes("Chrome ") ? `${baseMsg} (stderr: ${tail.slice(-300)})` : baseMsg,
      elapsedMs: Date.now() - started,
      details: null,
      flags: [...CHROME_BENCH_FLAGS, ...extraFlags],
    };
  } finally {
    if (page) page.close();
    if (browser) {
      if (targetId) {
        try {
          await browser.call("Target.closeTarget", { targetId }, 2_000);
        } catch {
          // Target may already be closed.
        }
      }
      browser.close();
    }
    child.kill("SIGKILL");
    await new Promise<void>((done) => {
      child.once("exit", () => done());
      setTimeout(done, 1_500);
    });
    rmSync(profileDir, { recursive: true, force: true });
  }
}

export function formatAuxResult(
  suite: SuiteName,
  status: number | null,
  signal: NodeJS.Signals | null,
  stdout: string,
  stderr: string,
  elapsedMs: number,
  reportText: string | null,
): SuiteRunResult {
  const unit = suite === "speedometer" ? "runs/min" : "score";
  if (signal === "SIGTERM" || status === null) {
    return {
      engine: "aux",
      ok: false,
      score: null,
      unit,
      firstError: stderr.trim().split("\n")[0] || `process terminated (signal=${String(signal)})`,
      elapsedMs,
      details: null,
      flags: ["render"],
    };
  }
  if (status !== 0) {
    const firstLine = (stderr.trim() || stdout.trim() || `exit code ${status}`).split("\n")[0];
    return {
      engine: "aux",
      ok: false,
      score: null,
      unit,
      firstError: firstLine.slice(0, 400),
      elapsedMs,
      details: null,
      flags: ["render"],
    };
  }
  if (reportText) {
    try {
      const parsed = asObject(parseJsonValue(reportText, "aux-report"), "aux-report");
      const errors = parsed.errors;
      if (Array.isArray(errors) && errors.length > 0) {
        return {
          engine: "aux",
          ok: false,
          score: null,
          unit,
          firstError: String(errors[0]).slice(0, 400),
          elapsedMs,
          details: parsed,
          flags: ["render"],
        };
      }
      const scriptErrors = parsed.script_error_messages;
      if (Array.isArray(scriptErrors) && scriptErrors.length > 0) {
        return {
          engine: "aux",
          ok: false,
          score: null,
          unit,
          firstError: String(scriptErrors[0]).slice(0, 400),
          elapsedMs,
          details: parsed,
          flags: ["render"],
        };
      }
      const consoleMsgs = parsed.console_messages;
      if (Array.isArray(consoleMsgs)) {
        const errMsg = consoleMsgs.find((msg) => String(msg).startsWith("Error:"));
        if (errMsg !== undefined) {
          return {
            engine: "aux",
            ok: false,
            score: null,
            unit,
            firstError: String(errMsg).slice(0, 400),
            elapsedMs,
            details: parsed,
            flags: ["render"],
          };
        }
      }
      return {
        engine: "aux",
        ok: false,
        score: null,
        unit,
        firstError: "does not finish: ae-shell-headless render has no interactive benchmark driver (TRUTH-06 replaces driver)",
        elapsedMs,
        details: parsed,
        flags: ["render"],
      };
    } catch (error) {
      return {
        engine: "aux",
        ok: false,
        score: null,
        unit,
        firstError: `malformed aux report JSON: ${error instanceof Error ? error.message : String(error)}`,
        elapsedMs,
        details: null,
        flags: ["render"],
      };
    }
  }
  return {
    engine: "aux",
    ok: false,
    score: null,
    unit,
    firstError: "does not finish: no benchmark score reported by ae-shell-headless",
    elapsedMs,
    details: null,
    flags: ["render"],
  };
}

export async function runAuxSuite(
  auxBinary: string,
  pin: BenchPin,
  url: string,
  timeoutMs: number,
): Promise<SuiteRunResult> {
  const workDir = mkdtempSync(join(tmpdir(), "aux-bench-aux-"));
  const pngPath = join(workDir, `${pin.name}.png`);
  const reportPath = join(workDir, `${pin.name}.json`);
  const started = Date.now();
  try {
    // Async spawn keeps this process's loopback static HTTP server responsive.
    const outcome = await new Promise<{
      status: number | null;
      signal: NodeJS.Signals | null;
      stdout: string;
      stderr: string;
    }>((resolveProc) => {
      const child = spawn(
        auxBinary,
        ["render", url, pngPath, "--width", "1280", "--height", "800", "--report", reportPath],
        { stdio: ["ignore", "pipe", "pipe"] },
      );
      let stdout = "";
      let stderr = "";
      let timedOut = false;
      child.stdout.on("data", (chunk: Buffer) => {
        if (stdout.length < 1_048_576) stdout += chunk.toString("utf8");
      });
      child.stderr.on("data", (chunk: Buffer) => {
        if (stderr.length < 1_048_576) stderr += chunk.toString("utf8");
      });
      const timer = setTimeout(() => {
        timedOut = true;
        child.kill("SIGTERM");
      }, timeoutMs);
      child.once("error", (err) => {
        clearTimeout(timer);
        resolveProc({ status: 1, signal: null, stdout, stderr: err.message });
      });
      child.once("close", (status, signal) => {
        clearTimeout(timer);
        resolveProc({
          status,
          signal: timedOut ? "SIGTERM" : signal,
          stdout,
          stderr: timedOut && stderr.trim().length === 0 ? `timed out after ${timeoutMs}ms` : stderr,
        });
      });
    });
    const elapsedMs = Date.now() - started;
    let reportText: string | null = null;
    try {
      reportText = readFileSync(reportPath, "utf8");
    } catch {
      reportText = null;
    }
    return formatAuxResult(
      pin.name,
      outcome.status,
      outcome.signal,
      outcome.stdout,
      outcome.stderr,
      elapsedMs,
      reportText,
    );
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
}
