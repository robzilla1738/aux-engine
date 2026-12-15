// Native macOS window (`ae-shell window --script`) pinned-journey runner.
// Translates pinned entries from evidence/compat-lab/journeys-100.json into genuine
// `ae-shell window --script` directives and emits `aux-engine/native-journey-report@1`
// JSON kept strictly separate from headless PNG metrics.

import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import { loadJourneyManifest, type PinnedJourneySpec } from "./journey-lab.ts";
import {
  asArray,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
} from "./json-schema.ts";
import {
  NATIVE_JOURNEY_REPORT_SCHEMA,
  parseNativeJourneyReport,
  summarizeNativeJourneyReport,
  type NativeJourneyEntry,
  type NativeJourneyReport,
  type NativeJourneyStatus,
} from "./native-report.ts";

export interface NativeScriptTranslation {
  scriptText: string;
  beforeScreenshotPath: string;
  afterScreenshotPath: string;
  linkTarget: string;
  expectsNavigation: boolean;
}

export interface ParsedNativeReceipt {
  eventsHandled: number;
  clicks: number;
  keys: number;
  navigations: number;
  navigationsStopped: number;
  navigationFailure: string;
  scriptsExecuted: number;
  scriptErrors: number;
  backingScale: number;
  journeySteps: number;
  journeyLog: string;
}

function parseIntField(map: Map<string, string>, key: string): number {
  const raw = map.get(key);
  if (!raw) return 0;
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) ? parsed : 0;
}

function parseFloatField(map: Map<string, string>, key: string, fallback: number): number {
  const raw = map.get(key);
  if (!raw) return fallback;
  const parsed = Number.parseFloat(raw);
  return Number.isFinite(parsed) ? parsed : fallback;
}

export function parseNativeReceipt(stdout: string): ParsedNativeReceipt {
  const fields = new Map<string, string>();
  for (const rawLine of stdout.split("\n")) {
    const idx = rawLine.indexOf("=");
    if (idx <= 0) continue;
    const key = rawLine.slice(0, idx).trim();
    const val = rawLine.slice(idx + 1).trim();
    fields.set(key, val);
  }
  return {
    eventsHandled: parseIntField(fields, "events_handled"),
    clicks: parseIntField(fields, "clicks"),
    keys: parseIntField(fields, "keys"),
    navigations: parseIntField(fields, "navigations"),
    navigationsStopped: parseIntField(fields, "navigations_stopped"),
    navigationFailure: fields.get("navigation_failure") ?? "",
    scriptsExecuted: parseIntField(fields, "scripts_executed"),
    scriptErrors: parseIntField(fields, "script_errors"),
    backingScale: parseFloatField(fields, "backing_scale", 1),
    journeySteps: parseIntField(fields, "journey_steps"),
    journeyLog: fields.get("journey_log") ?? "",
  };
}

export function extractValidatedLinkHints(validationPath: string): Map<string, string> {
  const hints = new Map<string, string>();
  if (!validationPath || !existsSync(validationPath)) return hints;
  const parsed = asObject(parseJsonValue(readFileSync(validationPath, "utf8"), validationPath), validationPath);
  const results = asArray(parsed.results, "validation.results");
  for (const item of results) {
    const row = asObject(item, "validation.result");
    const id = asString(row.id, "result.id");
    const exec = asObject(row.execution, "result.execution");
    if (optionalString(exec, "status", "") !== "passed") continue;
    const loadedUrl = optionalString(exec, "loadedUrl", "");
    const finalUrl = optionalString(exec, "finalUrl", "");
    if (!finalUrl || finalUrl === loadedUrl) continue;
    try {
      const target = new URL(finalUrl);
      const pathAndQuery = `${target.pathname}${target.search}`;
      if (pathAndQuery && pathAndQuery !== "/") {
        hints.set(id, pathAndQuery);
      }
    } catch {
      // Ignore unparseable URLs cleanly.
    }
  }
  return hints;
}

function hostToken(rawUrl: string): string {
  const hostname = new URL(rawUrl).hostname;
  return hostname.startsWith("www.") ? hostname.slice(4) : hostname;
}

export function translatePinnedJourneyToNativeScript(
  spec: PinnedJourneySpec,
  beforeScreenshotPath: string,
  afterScreenshotPath: string,
  validatedLinkPath = "",
): NativeScriptTranslation {
  const host = hostToken(spec.initialUrl);
  const navWaitMs = Math.min(45_000, Math.max(15_000, spec.timeoutMs));
  const lines: string[] = [
    "click_omnibox",
    `type ${spec.initialUrl}`,
    "key Enter",
    `wait_idle ${navWaitMs}`,
    "assert_no_error_page",
    `assert_url ${host}`,
    `screenshot ${beforeScreenshotPath}`,
  ];

  let expectsNavigation = false;
  let linkTarget = "";

  if (spec.input.kind === "navigate-same-origin-link" && validatedLinkPath) {
    expectsNavigation = true;
    linkTarget = validatedLinkPath;
    lines.push(
      `click_link ${validatedLinkPath}`,
      `wait_idle ${navWaitMs}`,
      "assert_no_error_page",
      `assert_url ${validatedLinkPath}`,
      `screenshot ${afterScreenshotPath}`,
      "click_back",
      "wait_ms 300",
      "assert_no_error_page",
      `assert_url ${host}`,
    );
  } else if (spec.input.kind === "text-input") {
    const query = spec.input.textValue ?? "aux engine";
    const scrollPx = spec.input.scrollDeltaY ?? 280;
    lines.push(
      "key Cmd+F",
      `type ${query}`,
      "key Enter",
      "wait_ms 250",
      "assert_no_error_page",
      "key Escape",
      `scroll_down ${scrollPx}`,
      "wait_ms 250",
      `screenshot ${afterScreenshotPath}`,
    );
  } else {
    const scrollPx = spec.input.scrollDeltaY ?? 360;
    const minScroll = spec.postcondition.minScrollDeltaPx ?? 80;
    lines.push(
      `scroll_down ${scrollPx}`,
      "wait_ms 300",
      `assert_scroll_gt ${minScroll}`,
      `screenshot ${afterScreenshotPath}`,
    );
  }

  lines.push("close");
  return {
    scriptText: `${lines.join("\n")}\n`,
    beforeScreenshotPath,
    afterScreenshotPath,
    linkTarget,
    expectsNavigation,
  };
}

export interface NativeJourneyClassification {
  status: NativeJourneyStatus;
  renderOk: boolean;
  navigationOk: boolean;
  inputOk: boolean;
  detail: string;
}

export function classifyNativeJourneyOutcome(
  exitCode: number | null,
  signal: string | null,
  timedOut: boolean,
  receipt: ParsedNativeReceipt,
  stderr: string,
  screenshotsValid: boolean,
  expectsNavigation: boolean,
): NativeJourneyClassification {
  const combined = `${receipt.navigationFailure} ${stderr} ${receipt.journeyLog}`.toLowerCase();
  const externalGate =
    combined.includes("http 403") ||
    combined.includes("http 429") ||
    combined.includes("http 401") ||
    combined.includes("cloudflare") ||
    combined.includes("js_challenge") ||
    combined.includes("err_cert") ||
    combined.includes("certificate");

  const crashed = signal !== null && !timedOut;
  const renderOk = !crashed && !timedOut && receipt.journeyLog.includes("assert_no_error_page:ok");
  const navigationOk = expectsNavigation
    ? exitCode === 0 && receipt.navigations >= 2
    : renderOk && receipt.navigations >= 1;
  const inputOk = !crashed && !timedOut && receipt.eventsHandled > 0 && receipt.journeySteps > 0;

  if (externalGate && exitCode !== 0) {
    return {
      status: "blocked-external",
      renderOk: false,
      navigationOk: false,
      inputOk: false,
      detail: (receipt.navigationFailure || stderr || "external-gate").slice(0, 180),
    };
  }

  if (exitCode === 0 && !crashed && !timedOut && screenshotsValid) {
    return {
      status: "passed",
      renderOk: true,
      navigationOk,
      inputOk: true,
      detail: `steps=${receipt.journeySteps}, scale=${receipt.backingScale}x, nav=${receipt.navigations}`,
    };
  }

  const reason = timedOut
    ? "process-timeout"
    : crashed
      ? `signal:${signal}`
      : !screenshotsValid && exitCode === 0
        ? "missing-or-empty-native-screenshot"
        : stderr.trim() || receipt.navigationFailure || `exit-${String(exitCode)}`;

  return {
    status: "failed",
    renderOk,
    navigationOk,
    inputOk,
    detail: reason.slice(0, 180),
  };
}

function resolveAeShellBinary(repoRoot: string, overridePath: string): string {
  if (overridePath) {
    const resolved = resolve(overridePath);
    if (!existsSync(resolved)) {
      throw new Error(`ae-shell binary not found at ${resolved}`);
    }
    return resolved;
  }
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  const releaseBin = join(targetDir, "release", "ae-shell");
  const debugBin = join(targetDir, "debug", "ae-shell");
  if (existsSync(releaseBin)) return releaseBin;
  if (existsSync(debugBin)) return debugBin;
  throw new Error(
    `ae-shell binary not found at ${releaseBin} or ${debugBin}. Build with cargo build -p ae-shell.`,
  );
}

function readEngineSha(repoRoot: string): string {
  try {
    return execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: repoRoot,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return "unknown";
  }
}

function isScreenshotValid(path: string): boolean {
  if (!existsSync(path)) return false;
  return statSync(path).size > 1000;
}

async function runSingleNativeJourney(
  binaryPath: string,
  spec: PinnedJourneySpec,
  workDir: string,
  shotsDir: string,
  width: number,
  height: number,
  theme: string,
  linkHint: string,
): Promise<NativeJourneyEntry> {
  const prefix = `${String(spec.rank).padStart(3, "0")}-${spec.id}`;
  const beforeShot = join(shotsDir, `${prefix}.before.png`);
  const afterShot = join(shotsDir, `${prefix}.after.png`);
  const scriptPath = join(workDir, `${prefix}.journey`);

  const translated = translatePinnedJourneyToNativeScript(spec, beforeShot, afterShot, linkHint);
  writeFileSync(scriptPath, translated.scriptText);

  const windowBudgetMs = Math.max(45_000, spec.timeoutMs * 2);
  const hardTimeoutMs = windowBudgetMs + 25_000;
  const started = Date.now();

  const procResult = await new Promise<{
    exitCode: number | null;
    signal: string | null;
    timedOut: boolean;
    stdout: string;
    stderr: string;
  }>((resolveRun) => {
    const child = spawn(
      binaryPath,
      [
        "window",
        "--width",
        String(width),
        "--height",
        String(height),
        "--theme",
        theme,
        "--timeout-ms",
        String(windowBudgetMs),
        "--script",
        scriptPath,
      ],
      {
        stdio: ["ignore", "pipe", "pipe"],
        env: { ...process.env, TMPDIR: workDir },
      },
    );
    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let settled = false;

    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGKILL");
    }, hardTimeoutMs);

    child.stdout.on("data", (chunk: Buffer) => {
      if (stdout.length < 32_768) stdout += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk: Buffer) => {
      if (stderr.length < 32_768) stderr += chunk.toString("utf8");
    });
    child.once("error", (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolveRun({ exitCode: null, signal: "SPAWN", timedOut: false, stdout, stderr: err.message });
    });
    child.once("close", (exitCode, signal) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolveRun({ exitCode, signal, timedOut, stdout, stderr });
    });
  });

  const elapsedMs = Date.now() - started;
  const receipt = parseNativeReceipt(procResult.stdout);
  const shotsValid = isScreenshotValid(beforeShot) && isScreenshotValid(afterShot);
  const classified = classifyNativeJourneyOutcome(
    procResult.exitCode,
    procResult.signal,
    procResult.timedOut,
    receipt,
    procResult.stderr,
    shotsValid,
    translated.expectsNavigation,
  );

  return {
    id: spec.id,
    url: spec.initialUrl,
    priority: spec.priority,
    status: classified.status,
    renderOk: classified.renderOk,
    scriptsExecuted: receipt.scriptsExecuted,
    scriptErrors: receipt.scriptErrors,
    navigationOk: classified.navigationOk,
    inputOk: classified.inputOk,
    crashed: procResult.signal !== null && !procResult.timedOut,
    timedOut: procResult.timedOut,
    elapsedMs,
    screenshotPath: isScreenshotValid(afterShot) ? afterShot : isScreenshotValid(beforeShot) ? beforeShot : "",
    detail: classified.detail,
  };
}

interface CliOptions {
  manifestPath: string;
  chromeValidationPath: string;
  binaryPath: string;
  priorityOnly: boolean;
  siteFilter: Set<string> | null;
  runLabel: string;
  width: number;
  height: number;
  theme: string;
  outDir: string;
  saveEvidencePath: string;
}

function parseCli(repoRoot: string): CliOptions {
  const args = process.argv.slice(2);
  let manifestPath = join(repoRoot, "evidence/compat-lab/journeys-100.json");
  let chromeValidationPath = join(
    repoRoot,
    "evidence/compat-lab/journeys-100-chrome-validation-2026-12-15.json",
  );
  let binaryPath = "";
  let priorityOnly = false;
  let siteFilter: Set<string> | null = null;
  let runLabel = `native-journeys-${new Date().toISOString().replaceAll(":", "-").slice(0, 19)}`;
  let width = 1120;
  let height = 760;
  let theme = "light";
  let outDir = "";
  let saveEvidencePath = "";

  for (let i = 0; i < args.length; i++) {
    const flag = args[i];
    if (flag === "--manifest" && i + 1 < args.length) {
      manifestPath = resolve(args[++i]);
    } else if (flag === "--chrome-validation" && i + 1 < args.length) {
      chromeValidationPath = resolve(args[++i]);
    } else if (flag === "--binary" && i + 1 < args.length) {
      binaryPath = resolve(args[++i]);
    } else if (flag === "--priority-only") {
      priorityOnly = true;
    } else if (flag === "--sites" && i + 1 < args.length) {
      siteFilter = new Set(args[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (flag === "--label" && i + 1 < args.length) {
      runLabel = args[++i];
    } else if (flag === "--width" && i + 1 < args.length) {
      width = Number(args[++i]);
    } else if (flag === "--height" && i + 1 < args.length) {
      height = Number(args[++i]);
    } else if (flag === "--theme" && i + 1 < args.length) {
      theme = args[++i];
    } else if (flag === "--out-dir" && i + 1 < args.length) {
      outDir = resolve(args[++i]);
    } else if (flag === "--save-evidence" && i + 1 < args.length) {
      saveEvidencePath = resolve(args[++i]);
    } else {
      throw new Error(`Unknown or incomplete option: ${flag}`);
    }
  }

  if (!outDir) {
    const baseTarget = process.env.CARGO_TARGET_DIR
      ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
      : join(repoRoot, "target-compat-lab");
    outDir = join(baseTarget, "runs", runLabel);
  }

  return {
    manifestPath,
    chromeValidationPath,
    binaryPath,
    priorityOnly,
    siteFilter,
    runLabel,
    width,
    height,
    theme,
    outDir,
    saveEvidencePath,
  };
}

async function runCli(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const opts = parseCli(repoRoot);
  const manifest = loadJourneyManifest(opts.manifestPath);
  const binaryPath = resolveAeShellBinary(repoRoot, opts.binaryPath);
  const engineSha = readEngineSha(repoRoot);
  const linkHints = extractValidatedLinkHints(opts.chromeValidationPath);

  let selected = manifest.journeys;
  if (opts.priorityOnly) {
    selected = selected.filter((j) => j.priority);
  }
  if (opts.siteFilter) {
    selected = selected.filter((j) => opts.siteFilter?.has(j.id) || opts.siteFilter?.has(j.initialUrl));
  }
  if (selected.length === 0) {
    throw new Error("No pinned journeys matched selection");
  }

  const workDir = join(opts.outDir, "scripts");
  const shotsDir = join(opts.outDir, "screenshots");
  mkdirSync(workDir, { recursive: true });
  mkdirSync(shotsDir, { recursive: true });

  console.log(
    `native-journey-lab: ${selected.length} native window journeys via ${binaryPath} ` +
      `(${opts.width}x${opts.height}, theme=${opts.theme}, engineSha=${engineSha.slice(0, 9)})`,
  );

  const entries: NativeJourneyEntry[] = [];
  const runSeq = async (idx: number): Promise<void> => {
    if (idx >= selected.length) return;
    const spec = selected[idx];
    const entry = await runSingleNativeJourney(
      binaryPath,
      spec,
      workDir,
      shotsDir,
      opts.width,
      opts.height,
      opts.theme,
      linkHints.get(spec.id) ?? "",
    );
    entries.push(entry);
    console.log(
      `[${idx + 1}/${selected.length}] #${spec.rank} ${spec.id} -> ${entry.status} ` +
        `(scripts=${entry.scriptsExecuted}/${entry.scriptErrors}, ${entry.elapsedMs}ms) | ${entry.detail}`,
    );
    await runSeq(idx + 1);
  };
  await runSeq(0);

  const report: NativeJourneyReport = parseNativeJourneyReport({
    schema: NATIVE_JOURNEY_REPORT_SCHEMA,
    runLabel: opts.runLabel,
    generatedAt: new Date().toISOString(),
    engineSha,
    shellTarget: "ae-shell-window",
    chromeVersion: "",
    viewport: { width: opts.width, height: opts.height, dpr: 2 },
    journeys: entries.map((e) => ({
      id: e.id,
      url: e.url,
      priority: e.priority,
      status: e.status,
      renderOk: e.renderOk,
      scriptsExecuted: e.scriptsExecuted,
      scriptErrors: e.scriptErrors,
      navigationOk: e.navigationOk,
      inputOk: e.inputOk,
      crashed: e.crashed,
      timedOut: e.timedOut,
      elapsedMs: e.elapsedMs,
      screenshotPath: e.screenshotPath,
      detail: e.detail,
    })),
  });

  const summary = summarizeNativeJourneyReport(report);
  const outReport = join(opts.outDir, "native-journey-report.json");
  writeFileSync(outReport, `${JSON.stringify(report, null, 2)}\n`);
  if (opts.saveEvidencePath) {
    // Strip machine-local screenshot paths before writing Git-tracked evidence JSON.
    const sanitizedJourneys: NativeJourneyEntry[] = [];
    for (const j of report.journeys) {
      sanitizedJourneys.push({
        id: j.id,
        url: j.url,
        priority: j.priority,
        status: j.status,
        renderOk: j.renderOk,
        scriptsExecuted: j.scriptsExecuted,
        scriptErrors: j.scriptErrors,
        navigationOk: j.navigationOk,
        inputOk: j.inputOk,
        crashed: j.crashed,
        timedOut: j.timedOut,
        elapsedMs: j.elapsedMs,
        screenshotPath: "",
        detail: j.detail,
      });
    }
    const sanitized: NativeJourneyReport = {
      schema: report.schema,
      runLabel: report.runLabel,
      generatedAt: report.generatedAt,
      engineSha: report.engineSha,
      shellTarget: report.shellTarget,
      chromeVersion: report.chromeVersion,
      viewport: report.viewport,
      journeys: sanitizedJourneys,
    };
    mkdirSync(dirname(opts.saveEvidencePath), { recursive: true });
    writeFileSync(opts.saveEvidencePath, `${JSON.stringify(sanitized, null, 2)}\n`);
  }

  console.log("--- NATIVE JOURNEY SUMMARY (ae-shell window — separate from headless) ---");
  console.log(
    `All denominator: ${summary.allPassed}/${summary.allDenominator} passed, ` +
      `${summary.allFailed} failed, ${summary.allBlockedExternal} blocked-external`,
  );
  console.log(
    `Matched reachable: ${summary.matchedReachablePassed}/${summary.matchedReachableDenominator} ` +
      `(${summary.matchedReachablePassRatePct}%)`,
  );
  console.log(`Saved: ${opts.saveEvidencePath || outReport}`);
}

const isMain = process.argv[1] && resolve(process.argv[1]) === resolve(import.meta.filename);
if (isMain) {
  await runCli();
}
