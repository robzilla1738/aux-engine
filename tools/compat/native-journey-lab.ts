// Native macOS window (`ae-shell window --script`) pinned-journey runner.
// Translates pinned entries from evidence/compat-lab/journeys-100.json into genuine
// `ae-shell window --script` directives and emits `aux-engine/native-journey-report@1`
// JSON kept strictly separate from headless PNG metrics.

import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import { detectChallengeUrl } from "./cdp-oracle.ts";
import { loadJourneyManifest, type PinnedJourneySpec } from "./journey-lab.ts";
import { asObject, parseJsonValue } from "./json-schema.ts";
import {
  computeNativeHeadlessOverlap,
  loadNativeJourneyReport,
  NATIVE_JOURNEY_REPORT_SCHEMA,
  parseNativeJourneyReport,
  summarizeNativeJourneyReport,
  type NativeJourneyEntry,
  type NativeJourneyReport,
  type NativeJourneyStatus,
} from "./native-report.ts";

export interface BatchSlice {
  offset: number;
  limit: number;
}

export function parseBatchSpec(raw: string): BatchSlice {
  const parts = raw.split(":");
  if (parts.length !== 2) {
    throw new Error(`--batch expects <offset:limit>, got '${raw}'`);
  }
  const offset = Number.parseInt(parts[0], 10);
  const limit = Number.parseInt(parts[1], 10);
  if (
    !Number.isInteger(offset) ||
    !Number.isInteger(limit) ||
    offset < 0 ||
    limit <= 0 ||
    String(offset) !== parts[0].trim() ||
    String(limit) !== parts[1].trim()
  ) {
    throw new Error(`--batch expects non-negative offset and positive limit, got '${raw}'`);
  }
  return { offset, limit };
}

export function selectJourneysForRun(
  allJourneys: PinnedJourneySpec[],
  priorityOnly: boolean,
  siteFilter: Set<string> | null,
  batch: BatchSlice | null,
): PinnedJourneySpec[] {
  let selected = allJourneys;
  if (priorityOnly) {
    selected = selected.filter((j) => j.priority);
  }
  if (siteFilter) {
    selected = selected.filter((j) => siteFilter.has(j.id) || siteFilter.has(j.initialUrl));
  }
  if (batch) {
    selected = selected.slice(batch.offset, batch.offset + batch.limit);
  }
  return selected;
}

export function mergeResumedJourneys(
  orderedSpecs: PinnedJourneySpec[],
  completedById: Map<string, NativeJourneyEntry>,
): NativeJourneyEntry[] {
  const merged: NativeJourneyEntry[] = [];
  for (const spec of orderedSpecs) {
    const existing = completedById.get(spec.id);
    if (existing) merged.push(existing);
  }
  return merged;
}

export interface NativeScriptTranslation {
  scriptText: string;
  beforeScreenshotPath: string;
  afterScreenshotPath: string;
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
  finalUrl: string;
  visibleWords: number;
  scrollY: number;
  crashed: boolean;
  errorPage: boolean;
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
    finalUrl: fields.get("final_url") ?? "",
    visibleWords: parseIntField(fields, "visible_words"),
    scrollY: parseIntField(fields, "scroll_y"),
    crashed: fields.get("crashed") === "true",
    errorPage: fields.get("error_page") === "true",
  };
}

export function translatePinnedJourneyToNativeScript(
  spec: PinnedJourneySpec,
  beforeScreenshotPath: string,
  afterScreenshotPath: string,
): NativeScriptTranslation {
  const csvOrigins = spec.allowedOrigins.join(", ");
  const navWaitMs = Math.min(45_000, Math.max(15_000, spec.timeoutMs));
  const lines: string[] = [
    "click_omnibox",
    `type ${spec.initialUrl}`,
    "key Enter",
    `wait_idle ${navWaitMs}`,
    "assert_no_error_page",
    `assert_origin_allowed ${csvOrigins}`,
    `assert_visible_words_gte ${spec.precondition.minVisibleWords}`,
    "save_url",
    `screenshot ${beforeScreenshotPath}`,
  ];

  let expectsNavigation = false;

  if (spec.input.kind === "navigate-same-origin-link") {
    expectsNavigation = true;
    const minDestWords = spec.postcondition.minDestinationWords ?? 10;
    lines.push(
      `click_same_origin_link ${csvOrigins}`,
      `wait_idle ${navWaitMs}`,
      "assert_no_error_page",
      "assert_url_changed",
      `assert_origin_allowed ${csvOrigins}`,
      `assert_visible_words_gte ${minDestWords}`,
      `screenshot ${afterScreenshotPath}`,
      "click_back",
      "wait_ms 300",
      "assert_no_error_page",
      `assert_origin_allowed ${csvOrigins}`,
    );
  } else if (spec.input.kind === "text-input") {
    const query = spec.input.textValue ?? "aux engine";
    const expected = spec.postcondition.expectedTextFragment ?? query;
    lines.push(
      "focus_text_input",
      `type ${query}`,
      "wait_ms 250",
      "assert_no_error_page",
      `assert_focused_value_contains ${expected}`,
      `assert_origin_allowed ${csvOrigins}`,
      `screenshot ${afterScreenshotPath}`,
    );
  } else {
    const scrollPx = spec.input.scrollDeltaY ?? 360;
    const minScroll = spec.postcondition.minScrollDeltaPx ?? 80;
    lines.push(
      `scroll_down ${scrollPx}`,
      "wait_ms 300",
      "key Tab",
      "wait_ms 150",
      "assert_no_error_page",
      `assert_scroll_or_focus_changed ${minScroll}`,
      `assert_origin_allowed ${csvOrigins}`,
      `screenshot ${afterScreenshotPath}`,
    );
  }

  lines.push("close");
  return {
    scriptText: `${lines.join("\n")}\n`,
    beforeScreenshotPath,
    afterScreenshotPath,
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
  const urlChallenge = receipt.finalUrl ? detectChallengeUrl(receipt.finalUrl) : "";
  const combined = `${receipt.navigationFailure} ${stderr} ${receipt.journeyLog} ${receipt.finalUrl}`.toLowerCase();
  const externalGate =
    urlChallenge !== "" ||
    combined.includes("http 403") ||
    combined.includes("http 429") ||
    combined.includes("http 401") ||
    combined.includes("cloudflare") ||
    combined.includes("js_challenge") ||
    combined.includes("err_cert") ||
    combined.includes("certificate");

  const crashed = (signal !== null && !timedOut) || receipt.crashed;
  const renderOk =
    !crashed && !timedOut && !receipt.errorPage && receipt.journeyLog.includes("assert_no_error_page:ok");
  const navigationOk = expectsNavigation
    ? exitCode === 0 && receipt.navigations >= 2
    : renderOk && receipt.navigations >= 1;
  const inputOk = !crashed && !timedOut && receipt.eventsHandled > 0 && receipt.journeySteps > 0;

  if (externalGate && (exitCode !== 0 || urlChallenge !== "")) {
    return {
      status: "blocked-external",
      renderOk: false,
      navigationOk: false,
      inputOk: false,
      detail: (urlChallenge || receipt.navigationFailure || stderr || "external-gate").slice(0, 180),
    };
  }

  if (exitCode === 0 && !crashed && !timedOut && !receipt.errorPage && screenshotsValid) {
    return {
      status: "passed",
      renderOk: true,
      navigationOk,
      inputOk: true,
      detail: `steps=${receipt.journeySteps}, words=${receipt.visibleWords}, scale=${receipt.backingScale}x, nav=${receipt.navigations}`,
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

const activeChildPids = new Set<number>();

function terminateChildGroup(pid: number | undefined): void {
  if (pid === undefined || pid <= 0) return;
  try {
    if (process.platform !== "win32") {
      // Negative PID terminates the entire POSIX process group (ae-shell + child ae-renderer).
      process.kill(-pid, "SIGKILL");
    } else {
      process.kill(pid, "SIGKILL");
    }
  } catch {
    // Process already exited.
  }
}

function cleanupAllActiveChildren(): void {
  for (const pid of activeChildPids) {
    terminateChildGroup(pid);
  }
  activeChildPids.clear();
}

function onTerminationSignal(): void {
  cleanupAllActiveChildren();
  process.exit(130);
}

async function runSingleNativeJourney(
  binaryPath: string,
  spec: PinnedJourneySpec,
  workDir: string,
  shotsDir: string,
  width: number,
  height: number,
  theme: string,
): Promise<NativeJourneyEntry> {
  const prefix = `${String(spec.rank).padStart(3, "0")}-${spec.id}`;
  const beforeShot = join(shotsDir, `${prefix}.before.png`);
  const afterShot = join(shotsDir, `${prefix}.after.png`);
  const scriptPath = join(workDir, `${prefix}.journey`);

  const translated = translatePinnedJourneyToNativeScript(spec, beforeShot, afterShot);
  writeFileSync(scriptPath, translated.scriptText);

  const windowBudgetMs = translated.expectsNavigation
    ? Math.max(90_000, spec.timeoutMs * 3)
    : Math.max(45_000, spec.timeoutMs * 2);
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
        detached: process.platform !== "win32",
        stdio: ["ignore", "pipe", "pipe"],
        env: { ...process.env, TMPDIR: workDir },
      },
    );
    const pid = child.pid;
    if (pid !== undefined) activeChildPids.add(pid);

    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let settled = false;

    const finish = (exitCode: number | null, signal: string | null): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (pid !== undefined) {
        activeChildPids.delete(pid);
        terminateChildGroup(pid);
      }
      resolveRun({ exitCode, signal, timedOut, stdout, stderr });
    };

    const timer = setTimeout(() => {
      timedOut = true;
      terminateChildGroup(pid);
    }, hardTimeoutMs);

    child.stdout.on("data", (chunk: Buffer) => {
      if (stdout.length < 32_768) stdout += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk: Buffer) => {
      if (stderr.length < 32_768) stderr += chunk.toString("utf8");
    });
    child.once("error", (err) => {
      stderr = err.message;
      finish(null, "SPAWN");
    });
    child.once("close", (exitCode, signal) => {
      finish(exitCode, signal);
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
    crashed: (procResult.signal !== null && !procResult.timedOut) || receipt.crashed,
    timedOut: procResult.timedOut,
    elapsedMs,
    screenshotPath: isScreenshotValid(afterShot) ? afterShot : isScreenshotValid(beforeShot) ? beforeShot : "",
    detail: classified.detail,
  };
}

interface CliOptions {
  manifestPath: string;
  binaryPath: string;
  runAll: boolean;
  priorityOnly: boolean;
  siteFilter: Set<string> | null;
  batch: BatchSlice | null;
  resumePath: string;
  headlessReportPath: string;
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
  let binaryPath = "";
  let runAll = false;
  let priorityOnly = false;
  let siteFilter: Set<string> | null = null;
  let batch: BatchSlice | null = null;
  let resumePath = "";
  let headlessReportPath = "";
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
    } else if (flag === "--binary" && i + 1 < args.length) {
      binaryPath = resolve(args[++i]);
    } else if (flag === "--all") {
      runAll = true;
    } else if (flag === "--priority-only") {
      priorityOnly = true;
    } else if (flag === "--sites" && i + 1 < args.length) {
      siteFilter = new Set(args[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (flag === "--batch" && i + 1 < args.length) {
      batch = parseBatchSpec(args[++i]);
    } else if (flag === "--resume" && i + 1 < args.length) {
      resumePath = resolve(args[++i]);
    } else if (flag === "--headless-report" && i + 1 < args.length) {
      headlessReportPath = resolve(args[++i]);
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
    binaryPath,
    runAll,
    priorityOnly,
    siteFilter,
    batch,
    resumePath,
    headlessReportPath,
    runLabel,
    width,
    height,
    theme,
    outDir,
    saveEvidencePath,
  };
}

function buildValidatedReport(
  opts: CliOptions,
  engineSha: string,
  entries: NativeJourneyEntry[],
): NativeJourneyReport {
  return parseNativeJourneyReport({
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
}

async function runCli(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const opts = parseCli(repoRoot);
  const manifest = loadJourneyManifest(opts.manifestPath);
  const binaryPath = resolveAeShellBinary(repoRoot, opts.binaryPath);
  const engineSha = readEngineSha(repoRoot);

  const selected = selectJourneysForRun(
    manifest.journeys,
    opts.runAll ? false : opts.priorityOnly,
    opts.runAll ? null : opts.siteFilter,
    opts.batch,
  );
  if (selected.length === 0) {
    throw new Error("No pinned journeys matched selection");
  }

  const completedById = new Map<string, NativeJourneyEntry>();
  if (opts.resumePath && existsSync(opts.resumePath)) {
    const prior = loadNativeJourneyReport(opts.resumePath);
    for (const entry of prior.journeys) {
      completedById.set(entry.id, entry);
    }
    console.log(`native-journey-lab: loaded ${completedById.size} prior results from ${opts.resumePath}`);
  }

  const workDir = join(opts.outDir, "scripts");
  const shotsDir = join(opts.outDir, "screenshots");
  const outReport = join(opts.outDir, "native-journey-report.json");
  mkdirSync(workDir, { recursive: true });
  mkdirSync(shotsDir, { recursive: true });

  process.on("SIGINT", onTerminationSignal);
  process.on("SIGTERM", onTerminationSignal);

  const toRun = selected.filter((spec) => !completedById.has(spec.id));
  console.log(
    `native-journey-lab: ${toRun.length} to run (${selected.length} selected, ${completedById.size} resumed) ` +
      `via ${binaryPath} (${opts.width}x${opts.height}, theme=${opts.theme}, engineSha=${engineSha.slice(0, 9)})`,
  );

  try {
    const runSeq = async (idx: number): Promise<void> => {
      if (idx >= toRun.length) return;
      const spec = toRun[idx];
      const entry = await runSingleNativeJourney(
        binaryPath,
        spec,
        workDir,
        shotsDir,
        opts.width,
        opts.height,
        opts.theme,
      );
      completedById.set(spec.id, entry);
      const checkpoint = buildValidatedReport(
        opts,
        engineSha,
        mergeResumedJourneys(manifest.journeys, completedById),
      );
      writeFileSync(outReport, `${JSON.stringify(checkpoint, null, 2)}\n`);
      console.log(
        `[${idx + 1}/${toRun.length}] #${spec.rank} ${spec.id} -> ${entry.status} ` +
          `(scripts=${entry.scriptsExecuted}/${entry.scriptErrors}, ${entry.elapsedMs}ms) | ${entry.detail}`,
      );
      await runSeq(idx + 1);
    };
    await runSeq(0);
  } finally {
    cleanupAllActiveChildren();
    process.off("SIGINT", onTerminationSignal);
    process.off("SIGTERM", onTerminationSignal);
  }

  const finalOrdered =
    opts.resumePath || opts.batch
      ? mergeResumedJourneys(manifest.journeys, completedById)
      : mergeResumedJourneys(selected, completedById);
  const report = buildValidatedReport(opts, engineSha, finalOrdered);
  const summary = summarizeNativeJourneyReport(report);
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
  if (opts.headlessReportPath && existsSync(opts.headlessReportPath)) {
    const headlessObj = asObject(
      parseJsonValue(readFileSync(opts.headlessReportPath, "utf8"), opts.headlessReportPath),
      opts.headlessReportPath,
    );
    const overlap = computeNativeHeadlessOverlap(report, headlessObj);
    console.log(
      `Overlap vs headless: ${overlap.nativePassedOnRecognizableDesktop}/${overlap.matchedSiteCount} ` +
        `native passed on recognizable desktop (priority: ${overlap.nativePassedOnPriorityRecognizableDesktop}, ` +
        `headless recognizable: ${overlap.headlessRecognizableDesktop}/${overlap.headlessDenominator})`,
    );
  }
  console.log(`Saved: ${opts.saveEvidencePath || outReport}`);
}

const isMain = process.argv[1] && resolve(process.argv[1]) === resolve(import.meta.filename);
if (isMain) {
  await runCli();
}
