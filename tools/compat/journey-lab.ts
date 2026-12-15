// Pinned 100-site journey manifest loader, validator, and Chrome for Testing runner.

import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import {
  ChromeOracle,
  resolveChromeForTestingBinary,
  type JourneyInputKind,
  type JourneyPostconditionKind,
  type PinnedJourneyExecution,
} from "./cdp-oracle.ts";
import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalNumber,
  optionalString,
  parseJsonValue,
} from "./json-schema.ts";
import type { ViewportSpec } from "./scoring.ts";

export interface JourneyPreconditionSpec {
  httpStatusMin: number;
  httpStatusMax: number;
  rejectChallengeOrAuthWall: boolean;
  minVisibleWords: number;
  requiredSelector: string;
}

export interface JourneyInputSpec {
  kind: JourneyInputKind;
  selector: string;
  textValue?: string;
  scrollDeltaY?: number;
  description: string;
}

export interface JourneyPostconditionSpec {
  kind: JourneyPostconditionKind;
  mustStayInAllowedOrigins: boolean;
  expectedTextFragment?: string;
  minDestinationWords?: number;
  minScrollDeltaPx?: number;
  description: string;
}

export interface JourneyResetSpec {
  strategy: "dispose-browser-context";
  clearStorageAndCookies: boolean;
  disposableProfile: boolean;
}

export interface JourneyEvidenceSpec {
  requiredFields: string[];
  captureBeforeAfterScreenshots: boolean;
}

export interface PinnedJourneySpec {
  rank: number;
  id: string;
  priority: boolean;
  category: string;
  initialUrl: string;
  viewport: ViewportSpec;
  allowedOrigins: string[];
  precondition: JourneyPreconditionSpec;
  input: JourneyInputSpec;
  postcondition: JourneyPostconditionSpec;
  reset: JourneyResetSpec;
  timeoutMs: number;
  evidence: JourneyEvidenceSpec;
}

export interface PinnedJourneyManifest {
  schema: string;
  version: string;
  corpusVersion: string;
  description: string;
  totalSites: number;
  journeys: PinnedJourneySpec[];
}

export interface JourneyValidationEntry {
  rank: number;
  id: string;
  priority: boolean;
  category: string;
  inputKind: JourneyInputKind;
  postconditionKind: JourneyPostconditionKind;
  execution: PinnedJourneyExecution;
}

export interface JourneyValidationSummary {
  allSitesDenominator: number;
  allSitesPassed: number;
  allSitesFailed: number;
  allSitesBlockedExternal: number;
  matchedReachableDenominator: number;
  matchedReachablePassed: number;
  matchedReachableFailed: number;
  matchedReachablePassRatePct: number;
  priorityDenominator: number;
  priorityReachable: number;
  priorityPassed: number;
}

function parseInputKind(raw: string): JourneyInputKind {
  if (raw === "text-input" || raw === "navigate-same-origin-link" || raw === "scroll-and-focus") {
    return raw;
  }
  throw new Error(`Invalid journey input kind: ${raw}`);
}

function parsePostconditionKind(raw: string): JourneyPostconditionKind {
  if (
    raw === "input-value-updated" ||
    raw === "same-origin-navigation" ||
    raw === "viewport-or-focus-changed"
  ) {
    return raw;
  }
  throw new Error(`Invalid journey postcondition kind: ${raw}`);
}

export function loadJourneyManifest(path: string): PinnedJourneyManifest {
  const root = asObject(parseJsonValue(readFileSync(path, "utf8"), "journeys"), "journeys");
  const schema = asString(root.schema, "journeys.schema");
  if (schema !== "aux-engine/compat-journeys@1") {
    throw new Error(`Unsupported journey manifest schema: ${schema}`);
  }
  const version = asString(root.version, "journeys.version");
  const corpusVersion = asString(root.corpusVersion, "journeys.corpusVersion");
  const description = asString(root.description, "journeys.description");
  const totalSites = asNumber(root.totalSites, "journeys.totalSites");
  const rawList = asArray(root.journeys, "journeys.journeys");

  const seenIds = new Set<string>();
  const journeys: PinnedJourneySpec[] = rawList.map((entry, idx) => {
    const obj = asObject(entry, `journeys[${idx}]`);
    const id = asString(obj.id, `journeys[${idx}].id`);
    if (seenIds.has(id)) {
      throw new Error(`Duplicate journey site id: ${id}`);
    }
    seenIds.add(id);

    const vpObj = asObject(obj.viewport, `journeys[${idx}].viewport`);
    const preObj = asObject(obj.precondition, `journeys[${idx}].precondition`);
    const inObj = asObject(obj.input, `journeys[${idx}].input`);
    const postObj = asObject(obj.postcondition, `journeys[${idx}].postcondition`);
    const resetObj = asObject(obj.reset, `journeys[${idx}].reset`);
    const evObj = asObject(obj.evidence, `journeys[${idx}].evidence`);

    const initialUrl = asString(obj.initialUrl, `journeys[${idx}].initialUrl`);
    const initialOrigin = new URL(initialUrl).origin;
    const allowedOrigins = asArray(obj.allowedOrigins, `journeys[${idx}].allowedOrigins`).map(
      (o, j) => {
        const origin = asString(o, `journeys[${idx}].allowedOrigins[${j}]`);
        if (new URL(origin).origin !== origin) {
          throw new Error(`Invalid origin '${origin}' in journey ${id}`);
        }
        return origin;
      },
    );
    if (!allowedOrigins.includes(initialOrigin)) {
      throw new Error(`Journey ${id} allowedOrigins must include initialUrl origin ${initialOrigin}`);
    }

    const strategy = asString(resetObj.strategy, `journeys[${idx}].reset.strategy`);
    if (strategy !== "dispose-browser-context") {
      throw new Error(`Journey ${id} uses unsupported reset strategy: ${strategy}`);
    }

    const inputSpec: JourneyInputSpec = {
      kind: parseInputKind(asString(inObj.kind, `journeys[${idx}].input.kind`)),
      selector: asString(inObj.selector, `journeys[${idx}].input.selector`),
      description: asString(inObj.description, `journeys[${idx}].input.description`),
    };
    const textVal = optionalString(inObj, "textValue", "");
    if (textVal) inputSpec.textValue = textVal;
    const scrollDelta = optionalNumber(inObj, "scrollDeltaY", 0);
    if (scrollDelta > 0) inputSpec.scrollDeltaY = scrollDelta;

    const postSpec: JourneyPostconditionSpec = {
      kind: parsePostconditionKind(asString(postObj.kind, `journeys[${idx}].postcondition.kind`)),
      mustStayInAllowedOrigins: asBoolean(
        postObj.mustStayInAllowedOrigins,
        `journeys[${idx}].postcondition.mustStayInAllowedOrigins`,
      ),
      description: asString(postObj.description, `journeys[${idx}].postcondition.description`),
    };
    const expectedFrag = optionalString(postObj, "expectedTextFragment", "");
    if (expectedFrag) postSpec.expectedTextFragment = expectedFrag;
    const minDestWords = optionalNumber(postObj, "minDestinationWords", 0);
    if (minDestWords > 0) postSpec.minDestinationWords = minDestWords;
    const minScroll = optionalNumber(postObj, "minScrollDeltaPx", 0);
    if (minScroll > 0) postSpec.minScrollDeltaPx = minScroll;

    const timeoutMs = asNumber(obj.timeoutMs, `journeys[${idx}].timeoutMs`);
    if (timeoutMs < 1000) {
      throw new Error(`Journey ${id} timeoutMs must be >= 1000`);
    }

    return {
      rank: asNumber(obj.rank, `journeys[${idx}].rank`),
      id,
      priority: asBoolean(obj.priority, `journeys[${idx}].priority`),
      category: asString(obj.category, `journeys[${idx}].category`),
      initialUrl,
      viewport: {
        name: asString(vpObj.name, `journeys[${idx}].viewport.name`),
        width: asNumber(vpObj.width, `journeys[${idx}].viewport.width`),
        height: asNumber(vpObj.height, `journeys[${idx}].viewport.height`),
        dpr: asNumber(vpObj.dpr, `journeys[${idx}].viewport.dpr`),
      },
      allowedOrigins,
      precondition: {
        httpStatusMin: asNumber(preObj.httpStatusMin, `journeys[${idx}].precondition.httpStatusMin`),
        httpStatusMax: asNumber(preObj.httpStatusMax, `journeys[${idx}].precondition.httpStatusMax`),
        rejectChallengeOrAuthWall: asBoolean(
          preObj.rejectChallengeOrAuthWall,
          `journeys[${idx}].precondition.rejectChallengeOrAuthWall`,
        ),
        minVisibleWords: asNumber(
          preObj.minVisibleWords,
          `journeys[${idx}].precondition.minVisibleWords`,
        ),
        requiredSelector: asString(
          preObj.requiredSelector,
          `journeys[${idx}].precondition.requiredSelector`,
        ),
      },
      input: inputSpec,
      postcondition: postSpec,
      reset: {
        strategy: "dispose-browser-context",
        clearStorageAndCookies: asBoolean(
          resetObj.clearStorageAndCookies,
          `journeys[${idx}].reset.clearStorageAndCookies`,
        ),
        disposableProfile: asBoolean(
          resetObj.disposableProfile,
          `journeys[${idx}].reset.disposableProfile`,
        ),
      },
      timeoutMs,
      evidence: {
        requiredFields: asArray(evObj.requiredFields, `journeys[${idx}].evidence.requiredFields`).map(
          (f, j) => asString(f, `journeys[${idx}].evidence.requiredFields[${j}]`),
        ),
        captureBeforeAfterScreenshots: asBoolean(
          evObj.captureBeforeAfterScreenshots,
          `journeys[${idx}].evidence.captureBeforeAfterScreenshots`,
        ),
      },
    };
  });

  if (journeys.length !== totalSites) {
    throw new Error(`Journey manifest totalSites (${totalSites}) != journeys.length (${journeys.length})`);
  }

  return { schema, version, corpusVersion, description, totalSites, journeys };
}

export function summarizeJourneyValidation(
  entries: JourneyValidationEntry[],
): JourneyValidationSummary {
  const allSitesDenominator = entries.length;
  const allSitesPassed = entries.filter((e) => e.execution.status === "passed").length;
  const allSitesFailed = entries.filter((e) => e.execution.status === "failed").length;
  const allSitesBlockedExternal = entries.filter(
    (e) => e.execution.status === "blocked-external",
  ).length;
  const reachable = entries.filter((e) => e.execution.status !== "blocked-external");
  const matchedReachableDenominator = reachable.length;
  const matchedReachablePassed = reachable.filter((e) => e.execution.status === "passed").length;
  const matchedReachableFailed = reachable.filter((e) => e.execution.status === "failed").length;
  const matchedReachablePassRatePct =
    matchedReachableDenominator === 0
      ? 0
      : Math.round((matchedReachablePassed / matchedReachableDenominator) * 1000) / 10;

  const priority = entries.filter((e) => e.priority);
  const priorityReachable = priority.filter((e) => e.execution.status !== "blocked-external").length;
  const priorityPassed = priority.filter((e) => e.execution.status === "passed").length;

  return {
    allSitesDenominator,
    allSitesPassed,
    allSitesFailed,
    allSitesBlockedExternal,
    matchedReachableDenominator,
    matchedReachablePassed,
    matchedReachableFailed,
    matchedReachablePassRatePct,
    priorityDenominator: priority.length,
    priorityReachable,
    priorityPassed,
  };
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

interface CliOptions {
  manifestPath: string;
  priorityOnly: boolean;
  siteFilter: Set<string> | null;
  outDir: string;
  saveEvidencePath: string;
  concurrency: number;
  captureScreenshots: boolean;
}

function parseCli(repoRoot: string): CliOptions {
  const args = process.argv.slice(2);
  let manifestPath = join(repoRoot, "evidence/compat-lab/journeys-100.json");
  let priorityOnly = false;
  let siteFilter: Set<string> | null = null;
  let outDir = "";
  let saveEvidencePath = "";
  let concurrency = 4;
  let captureScreenshots = false;

  for (let i = 0; i < args.length; i++) {
    const flag = args[i];
    if (flag === "--manifest" && i + 1 < args.length) {
      manifestPath = resolve(args[++i]);
    } else if (flag === "--priority-only") {
      priorityOnly = true;
    } else if (flag === "--sites" && i + 1 < args.length) {
      siteFilter = new Set(args[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (flag === "--out-dir" && i + 1 < args.length) {
      outDir = resolve(args[++i]);
    } else if (flag === "--save-evidence" && i + 1 < args.length) {
      saveEvidencePath = resolve(args[++i]);
    } else if (flag === "--concurrency" && i + 1 < args.length) {
      concurrency = Math.max(1, Math.min(8, Number(args[++i])));
    } else if (flag === "--screenshots") {
      captureScreenshots = true;
    } else {
      throw new Error(`Unknown or incomplete option: ${flag}`);
    }
  }

  if (!outDir) {
    const baseTarget = process.env.CARGO_TARGET_DIR
      ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
      : join(repoRoot, "target-compat-lab");
    outDir = join(baseTarget, "runs", "journeys-chrome-validation");
  }
  return {
    manifestPath,
    priorityOnly,
    siteFilter,
    outDir,
    saveEvidencePath,
    concurrency,
    captureScreenshots,
  };
}

async function runCli(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const opts = parseCli(repoRoot);
  const manifest = loadJourneyManifest(opts.manifestPath);
  const chromeInfo = resolveChromeForTestingBinary(repoRoot);
  const engineSha = readEngineSha(repoRoot);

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

  const shotsDir = join(opts.outDir, "screenshots");
  mkdirSync(shotsDir, { recursive: true });
  const oracle = new ChromeOracle(chromeInfo.binaryPath, join(opts.outDir, ".chrome-profile"));
  await oracle.start();

  console.log(
    `journey-lab: validating ${selected.length} journeys on Chrome ${chromeInfo.version} ` +
      `(concurrency=${opts.concurrency}, engineSha=${engineSha.slice(0, 9)})`,
  );

  const ordered = Array.from<JourneyValidationEntry | null>({ length: selected.length }).fill(null);
  let nextIdx = 0;
  let completed = 0;

  const worker = async (): Promise<void> => {
    const idx = nextIdx++;
    if (idx >= selected.length) return;
    const spec = selected[idx];
    const prefix = join(shotsDir, `${String(spec.rank).padStart(3, "0")}-${spec.id}`);
    const execution = await oracle.executePinnedJourney({
      initialUrl: spec.initialUrl,
      width: spec.viewport.width,
      height: spec.viewport.height,
      allowedOrigins: spec.allowedOrigins,
      precondition: spec.precondition,
      input: spec.input,
      postcondition: spec.postcondition,
      timeoutMs: spec.timeoutMs,
      beforeScreenshotPath: opts.captureScreenshots ? `${prefix}.before.png` : undefined,
      afterScreenshotPath: opts.captureScreenshots ? `${prefix}.after.png` : undefined,
    });
    ordered[idx] = {
      rank: spec.rank,
      id: spec.id,
      priority: spec.priority,
      category: spec.category,
      inputKind: spec.input.kind,
      postconditionKind: spec.postcondition.kind,
      execution,
    };
    completed++;
    console.log(
      `[${completed}/${selected.length}] #${spec.rank} ${spec.id} (${spec.input.kind}) -> ` +
        `${execution.status} | ${execution.reason} | ${execution.postconditionDetail || execution.preconditionDetail}`,
    );
    await worker();
  };

  try {
    await Promise.all(
      Array.from({ length: Math.min(opts.concurrency, selected.length) }, () => worker()),
    );
  } finally {
    await oracle.stop();
  }

  const entries = ordered.flatMap((e) => (e ? [e] : []));
  const summary = summarizeJourneyValidation(entries);
  const report = {
    schema: "aux-engine/compat-journeys-validation@1",
    generatedAt: new Date().toISOString(),
    engineSha,
    chromeVersion: chromeInfo.version,
    manifestVersion: manifest.version,
    corpusVersion: manifest.corpusVersion,
    summary,
    results: entries,
  };

  const outSummary = join(opts.outDir, "validation-summary.json");
  writeFileSync(outSummary, `${JSON.stringify(report, null, 2)}\n`);
  if (opts.saveEvidencePath) {
    mkdirSync(dirname(opts.saveEvidencePath), { recursive: true });
    writeFileSync(opts.saveEvidencePath, `${JSON.stringify(report, null, 2)}\n`);
  }

  console.log("--- JOURNEY VALIDATION SUMMARY (Chrome for Testing) ---");
  console.log(
    `All-site denominator: ${summary.allSitesPassed}/${summary.allSitesDenominator} passed, ` +
      `${summary.allSitesFailed} failed, ${summary.allSitesBlockedExternal} blocked-external`,
  );
  console.log(
    `Matched-reachable: ${summary.matchedReachablePassed}/${summary.matchedReachableDenominator} passed ` +
      `(${summary.matchedReachablePassRatePct}%)`,
  );
  console.log(
    `Priority: ${summary.priorityPassed}/${summary.priorityDenominator} all ` +
      `(${summary.priorityPassed}/${summary.priorityReachable} reachable)`,
  );
  console.log(`Saved: ${opts.saveEvidencePath || outSummary}`);
}

const isMain = process.argv[1] && resolve(process.argv[1]) === resolve(import.meta.filename);
if (isMain) {
  await runCli();
}
