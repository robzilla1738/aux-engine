// Schema, strict boundary loader, dual-scoring summarizer, and historical loophole audit
// for native ae-shell journey reports.
// Always keeps native window verification results strictly separate from headless PNG metrics.

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalBoolean,
  optionalNumber,
  optionalString,
  parseJsonValue,
  type JsonObject,
  type JsonValue,
} from "./json-schema.ts";

export const NATIVE_JOURNEY_REPORT_SCHEMA = "aux-engine/native-journey-report@1";
export const NATIVE_JOURNEY_REPORT_SCHEMA_V3 = "aux-engine/native-journey-report@2";
export const NATIVE_SCORING_LEGACY = "v1-native-legacy";
export const NATIVE_SCORING_STRICT = "v3-strict";

export type NativeJourneyReportSchema =
  | typeof NATIVE_JOURNEY_REPORT_SCHEMA
  | typeof NATIVE_JOURNEY_REPORT_SCHEMA_V3;

export type NativeJourneyStatus = "passed" | "failed" | "blocked-external";

export interface NativeViewportSpec {
  width: number;
  height: number;
  dpr: number;
}

export interface NativeBinaryIdentity {
  targetLabel: string;
  binarySha256: string;
  machoUuid: string;
}

export interface NativeStrictVerification {
  legacyStatus: NativeJourneyStatus;
  strictStatus: NativeJourneyStatus;
  closeReason: string;
  framesPresented: number;
  expectedStepCount: number;
  observedStepCount: number;
  orderedStepsOk: boolean;
  terminalCloseOk: boolean;
  taskAssertionsOk: boolean;
  destinationStateOk: boolean;
  beforeCaptureValid: boolean;
  afterCaptureValid: boolean;
  capturesDistinct: boolean;
  pixelDiffRatio: number;
  failureReasons: string[];
  artifactDir: string;
}

export interface NativeJourneyEntry {
  id: string;
  url: string;
  priority: boolean;
  status: NativeJourneyStatus;
  renderOk: boolean;
  scriptsExecuted: number;
  scriptErrors: number;
  navigationOk: boolean;
  inputOk: boolean;
  crashed: boolean;
  timedOut: boolean;
  elapsedMs: number;
  screenshotPath: string;
  detail: string;
  strictVerification?: NativeStrictVerification;
}

export interface NativeHarnessCorrectionSummary {
  legacyPassedStrictFailed: number;
  legacyPassedStrictFailedIds: string[];
  deltaPassed: number;
}

export interface NativeDualScoringSummary {
  legacyScoringVersion: typeof NATIVE_SCORING_LEGACY;
  strictScoringVersion: typeof NATIVE_SCORING_STRICT;
  legacy: NativeJourneySummary;
  strict: NativeJourneySummary;
  harnessCorrections: NativeHarnessCorrectionSummary;
}

export interface NativeJourneyReport {
  schema: NativeJourneyReportSchema;
  scoringVersion?: string;
  legacyScoringVersion?: string;
  runLabel: string;
  generatedAt: string;
  engineSha: string;
  shellTarget: string;
  chromeVersion: string;
  binaryIdentity?: NativeBinaryIdentity;
  viewport: NativeViewportSpec;
  dualScoringSummary?: NativeDualScoringSummary;
  journeys: NativeJourneyEntry[];
}

export interface NativeJourneySummary {
  allDenominator: number;
  allPassed: number;
  allFailed: number;
  allBlockedExternal: number;
  matchedReachableDenominator: number;
  matchedReachablePassed: number;
  matchedReachablePassRatePct: number;
  renderOkCount: number;
  zeroScriptErrorsCount: number;
  navigationOkCount: number;
  inputOkCount: number;
  crashes: number;
  timeouts: number;
}

export interface NativeHeadlessOverlapSummary {
  nativeDenominator: number;
  nativePassed: number;
  headlessDenominator: number;
  headlessRecognizableDesktop: number;
  matchedSiteCount: number;
  nativePassedOnRecognizableDesktop: number;
  nativePassedOnPriorityRecognizableDesktop: number;
  nativePassedOnRecognizableIds: string[];
}

export interface HistoricalJourneySpecMinimal {
  id: string;
  input: { kind: "navigate-same-origin-link" | "text-input" | "scroll-or-focus" };
}

export interface HistoricalLoopholeFinding {
  id: string;
  inputKind: "navigate-same-origin-link" | "text-input" | "scroll-or-focus";
  expectedSteps: number;
  observedSteps: number | null;
  elapsedMs: number;
  detail: string;
  reasons: string[];
}

export interface HistoricalNativeAudit {
  runLabel: string;
  engineSha: string;
  legacySummary: NativeJourneySummary;
  strictSummary: NativeJourneySummary;
  harnessCorrections: NativeHarnessCorrectionSummary;
  findings: HistoricalLoopholeFinding[];
}

export function expectedStepCountForInputKind(
  kind: "navigate-same-origin-link" | "text-input" | "scroll-or-focus",
): number {
  if (kind === "navigate-same-origin-link") return 21;
  if (kind === "text-input") return 17;
  return 18;
}

function parseNativeStatus(raw: string, context: string): NativeJourneyStatus {
  if (raw === "passed" || raw === "failed" || raw === "blocked-external") {
    return raw;
  }
  throw new Error(`${context}: invalid status '${raw}'`);
}

function parseStrictVerification(
  raw: JsonValue | undefined,
  context: string,
): NativeStrictVerification | undefined {
  if (raw === undefined || raw === null) return undefined;
  const obj = asObject(raw, context);
  const rawReasons = asArray(obj.failureReasons ?? [], `${context}.failureReasons`);
  const failureReasons = rawReasons.map((r, idx) => asString(r, `${context}.failureReasons[${idx}]`));
  return {
    legacyStatus: parseNativeStatus(asString(obj.legacyStatus, `${context}.legacyStatus`), context),
    strictStatus: parseNativeStatus(asString(obj.strictStatus, `${context}.strictStatus`), context),
    closeReason: optionalString(obj, "closeReason", ""),
    framesPresented: optionalNumber(obj, "framesPresented", 0),
    expectedStepCount: asNumber(obj.expectedStepCount, `${context}.expectedStepCount`),
    observedStepCount: asNumber(obj.observedStepCount, `${context}.observedStepCount`),
    orderedStepsOk: asBoolean(obj.orderedStepsOk, `${context}.orderedStepsOk`),
    terminalCloseOk: asBoolean(obj.terminalCloseOk, `${context}.terminalCloseOk`),
    taskAssertionsOk: asBoolean(obj.taskAssertionsOk, `${context}.taskAssertionsOk`),
    destinationStateOk: asBoolean(obj.destinationStateOk, `${context}.destinationStateOk`),
    beforeCaptureValid: asBoolean(obj.beforeCaptureValid, `${context}.beforeCaptureValid`),
    afterCaptureValid: asBoolean(obj.afterCaptureValid, `${context}.afterCaptureValid`),
    capturesDistinct: asBoolean(obj.capturesDistinct, `${context}.capturesDistinct`),
    pixelDiffRatio: optionalNumber(obj, "pixelDiffRatio", 0),
    failureReasons,
    artifactDir: optionalString(obj, "artifactDir", ""),
  };
}

function parseBinaryIdentity(
  raw: JsonValue | undefined,
  context: string,
): NativeBinaryIdentity | undefined {
  if (raw === undefined || raw === null) return undefined;
  const obj = asObject(raw, context);
  return {
    targetLabel: asString(obj.targetLabel, `${context}.targetLabel`),
    binarySha256: optionalString(obj, "binarySha256", ""),
    machoUuid: optionalString(obj, "machoUuid", ""),
  };
}

function summarizeEntries(rows: NativeJourneyEntry[]): NativeJourneySummary {
  const allDenominator = rows.length;
  const allPassed = rows.filter((r) => r.status === "passed").length;
  const allFailed = rows.filter((r) => r.status === "failed").length;
  const allBlockedExternal = rows.filter((r) => r.status === "blocked-external").length;
  const reachable = rows.filter((r) => r.status !== "blocked-external");
  const matchedReachableDenominator = reachable.length;
  const matchedReachablePassed = reachable.filter((r) => r.status === "passed").length;
  const matchedReachablePassRatePct =
    matchedReachableDenominator === 0
      ? 0
      : Math.round((matchedReachablePassed / matchedReachableDenominator) * 1000) / 10;

  return {
    allDenominator,
    allPassed,
    allFailed,
    allBlockedExternal,
    matchedReachableDenominator,
    matchedReachablePassed,
    matchedReachablePassRatePct,
    renderOkCount: rows.filter((r) => r.renderOk).length,
    zeroScriptErrorsCount: rows.filter(
      (r) => r.renderOk && r.scriptErrors === 0 && !r.crashed && !r.timedOut,
    ).length,
    navigationOkCount: rows.filter((r) => r.navigationOk).length,
    inputOkCount: rows.filter((r) => r.inputOk).length,
    crashes: rows.filter((r) => r.crashed).length,
    timeouts: rows.filter((r) => r.timedOut).length,
  };
}

export function summarizeNativeJourneyDual(entries: NativeJourneyEntry[]): NativeDualScoringSummary {
  const legacyEntries: NativeJourneyEntry[] = [];
  const strictEntries: NativeJourneyEntry[] = [];
  const legacyPassedStrictFailedIds: string[] = [];

  for (const entry of entries) {
    const legacyStatus = entry.strictVerification?.legacyStatus ?? entry.status;
    const strictStatus = entry.strictVerification?.strictStatus ?? entry.status;
    legacyEntries.push({
      id: entry.id,
      url: entry.url,
      priority: entry.priority,
      status: legacyStatus,
      renderOk: legacyStatus === "passed" ? true : entry.renderOk,
      scriptsExecuted: entry.scriptsExecuted,
      scriptErrors: entry.scriptErrors,
      navigationOk: entry.navigationOk,
      inputOk: legacyStatus === "passed" ? true : entry.inputOk,
      crashed: entry.crashed,
      timedOut: entry.timedOut,
      elapsedMs: entry.elapsedMs,
      screenshotPath: entry.screenshotPath,
      detail: entry.detail,
    });
    strictEntries.push({
      id: entry.id,
      url: entry.url,
      priority: entry.priority,
      status: strictStatus,
      renderOk: entry.renderOk,
      scriptsExecuted: entry.scriptsExecuted,
      scriptErrors: entry.scriptErrors,
      navigationOk: entry.navigationOk,
      inputOk: entry.inputOk,
      crashed: entry.crashed,
      timedOut: entry.timedOut,
      elapsedMs: entry.elapsedMs,
      screenshotPath: entry.screenshotPath,
      detail: entry.detail,
    });
    if (legacyStatus === "passed" && strictStatus !== "passed") {
      legacyPassedStrictFailedIds.push(entry.id);
    }
  }

  const legacy = summarizeEntries(legacyEntries);
  const strict = summarizeEntries(strictEntries);
  return {
    legacyScoringVersion: NATIVE_SCORING_LEGACY,
    strictScoringVersion: NATIVE_SCORING_STRICT,
    legacy,
    strict,
    harnessCorrections: {
      legacyPassedStrictFailed: legacyPassedStrictFailedIds.length,
      legacyPassedStrictFailedIds,
      deltaPassed: strict.allPassed - legacy.allPassed,
    },
  };
}

export function parseNativeJourneyReport(
  root: JsonObject,
  context = "native-report",
): NativeJourneyReport {
  const schemaRaw = asString(root.schema, `${context}.schema`);
  let schema: NativeJourneyReportSchema;
  if (schemaRaw === NATIVE_JOURNEY_REPORT_SCHEMA) {
    schema = NATIVE_JOURNEY_REPORT_SCHEMA;
  } else if (schemaRaw === NATIVE_JOURNEY_REPORT_SCHEMA_V3) {
    schema = NATIVE_JOURNEY_REPORT_SCHEMA_V3;
  } else {
    throw new Error(
      `${context}: expected schema '${NATIVE_JOURNEY_REPORT_SCHEMA}' or '${NATIVE_JOURNEY_REPORT_SCHEMA_V3}', got '${schemaRaw}'`,
    );
  }
  const vpObj = asObject(root.viewport, `${context}.viewport`);
  const rawJourneys = asArray(root.journeys, `${context}.journeys`);
  const journeys: NativeJourneyEntry[] = rawJourneys.map((item, idx) => {
    const obj = asObject(item, `${context}.journeys[${idx}]`);
    const strictVerification = parseStrictVerification(
      obj.strictVerification,
      `${context}.journeys[${idx}].strictVerification`,
    );
    const entry: NativeJourneyEntry = {
      id: asString(obj.id, `${context}.journeys[${idx}].id`),
      url: asString(obj.url, `${context}.journeys[${idx}].url`),
      priority: asBoolean(obj.priority, `${context}.journeys[${idx}].priority`),
      status: parseNativeStatus(
        asString(obj.status, `${context}.journeys[${idx}].status`),
        `${context}.journeys[${idx}]`,
      ),
      renderOk: asBoolean(obj.renderOk, `${context}.journeys[${idx}].renderOk`),
      scriptsExecuted: asNumber(obj.scriptsExecuted, `${context}.journeys[${idx}].scriptsExecuted`),
      scriptErrors: asNumber(obj.scriptErrors, `${context}.journeys[${idx}].scriptErrors`),
      navigationOk: asBoolean(obj.navigationOk, `${context}.journeys[${idx}].navigationOk`),
      inputOk: asBoolean(obj.inputOk, `${context}.journeys[${idx}].inputOk`),
      crashed: asBoolean(obj.crashed, `${context}.journeys[${idx}].crashed`),
      timedOut: asBoolean(obj.timedOut, `${context}.journeys[${idx}].timedOut`),
      elapsedMs: asNumber(obj.elapsedMs, `${context}.journeys[${idx}].elapsedMs`),
      screenshotPath: optionalString(obj, "screenshotPath", ""),
      detail: optionalString(obj, "detail", ""),
    };
    if (strictVerification !== undefined) {
      entry.strictVerification = strictVerification;
    }
    return entry;
  });

  const report: NativeJourneyReport = {
    schema,
    runLabel: asString(root.runLabel, `${context}.runLabel`),
    generatedAt: asString(root.generatedAt, `${context}.generatedAt`),
    engineSha: asString(root.engineSha, `${context}.engineSha`),
    shellTarget: asString(root.shellTarget, `${context}.shellTarget`),
    chromeVersion: optionalString(root, "chromeVersion", ""),
    viewport: {
      width: asNumber(vpObj.width, `${context}.viewport.width`),
      height: asNumber(vpObj.height, `${context}.viewport.height`),
      dpr: asNumber(vpObj.dpr, `${context}.viewport.dpr`),
    },
    journeys,
  };

  const binaryIdentity = parseBinaryIdentity(root.binaryIdentity, `${context}.binaryIdentity`);
  if (binaryIdentity !== undefined) {
    report.binaryIdentity = binaryIdentity;
  }

  if (schema === NATIVE_JOURNEY_REPORT_SCHEMA_V3) {
    report.scoringVersion = optionalString(root, "scoringVersion", NATIVE_SCORING_STRICT);
    report.legacyScoringVersion = optionalString(
      root,
      "legacyScoringVersion",
      NATIVE_SCORING_LEGACY,
    );
    report.dualScoringSummary = summarizeNativeJourneyDual(journeys);
    if (root.dualScoringSummary !== undefined && root.dualScoringSummary !== null) {
      // Validate shape if present, while recomputing canonical values from entries.
      const dualObj = asObject(root.dualScoringSummary, `${context}.dualScoringSummary`);
      optionalBoolean(dualObj, "recomputed", true);
    }
  }

  return report;
}

export function loadNativeJourneyReport(path: string): NativeJourneyReport {
  const parsed = asObject(parseJsonValue(readFileSync(path, "utf8"), path), path);
  return parseNativeJourneyReport(parsed, path);
}

export function loadNativeJourneyReportsFromDir(evidenceDir: string): NativeJourneyReport[] {
  if (!existsSync(evidenceDir)) return [];
  const files = readdirSync(evidenceDir)
    .filter((name) => name.endsWith(".json"))
    .toSorted();
  const reports: NativeJourneyReport[] = [];
  for (const file of files) {
    try {
      const parsed = asObject(
        parseJsonValue(readFileSync(join(evidenceDir, file), "utf8"), file),
        file,
      );
      if (
        parsed.schema !== NATIVE_JOURNEY_REPORT_SCHEMA &&
        parsed.schema !== NATIVE_JOURNEY_REPORT_SCHEMA_V3
      ) {
        continue;
      }
      reports.push(parseNativeJourneyReport(parsed, file));
    } catch {
      // Non-native evidence JSON files are skipped cleanly.
    }
  }
  return reports;
}

export function summarizeNativeJourneyReport(report: NativeJourneyReport): NativeJourneySummary {
  return summarizeEntries(report.journeys);
}

// Re-audits immutable historical `@1` native journey reports against the pinned manifest
// to quantify passes that relied on the legacy early-exit/missing-predicate loophole.
export function auditHistoricalNativeReport(
  report: NativeJourneyReport,
  manifestJourneys: HistoricalJourneySpecMinimal[],
): HistoricalNativeAudit {
  const kindById = new Map<string, "navigate-same-origin-link" | "text-input" | "scroll-or-focus">();
  for (const spec of manifestJourneys) {
    kindById.set(spec.id, spec.input.kind);
  }

  const strictEntries: NativeJourneyEntry[] = [];
  const findings: HistoricalLoopholeFinding[] = [];
  const legacyPassedStrictFailedIds: string[] = [];

  for (const entry of report.journeys) {
    const kind = kindById.get(entry.id);
    if (entry.status !== "passed" || kind === undefined) {
      strictEntries.push(entry);
      continue;
    }

    const expectedSteps = expectedStepCountForInputKind(kind);
    const stepMatch = /\bsteps=(\d+)\b/.exec(entry.detail);
    const observedSteps = stepMatch ? Number.parseInt(stepMatch[1], 10) : null;
    const reasons: string[] = [];

    if (!entry.renderOk) reasons.push("render-not-ok");
    if (!entry.navigationOk) reasons.push("navigation-not-ok");
    if (!entry.inputOk) reasons.push("input-not-ok");
    if (entry.crashed) reasons.push("crashed");
    if (entry.timedOut) reasons.push("timed-out");
    if (observedSteps === null) {
      reasons.push("missing-step-count");
    } else if (observedSteps < expectedSteps) {
      reasons.push(`incomplete-steps:${observedSteps}/${expectedSteps}`);
    }

    if (reasons.length > 0) {
      legacyPassedStrictFailedIds.push(entry.id);
      findings.push({
        id: entry.id,
        inputKind: kind,
        expectedSteps,
        observedSteps,
        elapsedMs: entry.elapsedMs,
        detail: entry.detail,
        reasons,
      });
      strictEntries.push({
        id: entry.id,
        url: entry.url,
        priority: entry.priority,
        status: "failed",
        renderOk: entry.renderOk,
        scriptsExecuted: entry.scriptsExecuted,
        scriptErrors: entry.scriptErrors,
        navigationOk: entry.navigationOk,
        inputOk: entry.inputOk,
        crashed: entry.crashed,
        timedOut: entry.timedOut,
        elapsedMs: entry.elapsedMs,
        screenshotPath: entry.screenshotPath,
        detail: `strict-audit-failed(${reasons.join(",")}) | ${entry.detail}`,
      });
    } else {
      strictEntries.push(entry);
    }
  }

  const legacySummary = summarizeEntries(report.journeys);
  const strictSummary = summarizeEntries(strictEntries);

  return {
    runLabel: report.runLabel,
    engineSha: report.engineSha,
    legacySummary,
    strictSummary,
    harnessCorrections: {
      legacyPassedStrictFailed: legacyPassedStrictFailedIds.length,
      legacyPassedStrictFailedIds,
      deltaPassed: strictSummary.allPassed - legacySummary.allPassed,
    },
    findings,
  };
}

export function computeNativeHeadlessOverlap(
  nativeReport: NativeJourneyReport,
  headlessCompactReport: JsonObject,
): NativeHeadlessOverlapSummary {
  const rawSites = asArray(headlessCompactReport.sites, "headless.sites");
  const recognizableById = new Map<string, boolean>();
  let headlessRecognizableDesktop = 0;

  for (let i = 0; i < rawSites.length; i++) {
    const site = asObject(rawSites[i], `headless.sites[${i}]`);
    const id = asString(site.id, `headless.sites[${i}].id`);
    const desktop = asObject(site.desktop, `headless.sites[${i}].desktop`);
    const rec = asBoolean(
      desktop.recognizablyCorrect,
      `headless.sites[${i}].desktop.recognizablyCorrect`,
    );
    recognizableById.set(id, rec);
    if (rec) headlessRecognizableDesktop++;
  }

  let matchedSiteCount = 0;
  let nativePassedOnRecognizableDesktop = 0;
  let nativePassedOnPriorityRecognizableDesktop = 0;
  const nativePassedOnRecognizableIds: string[] = [];

  for (const entry of nativeReport.journeys) {
    const rec = recognizableById.get(entry.id);
    if (rec === undefined) continue;
    matchedSiteCount++;
    if (entry.status === "passed" && rec) {
      nativePassedOnRecognizableDesktop++;
      if (entry.priority) nativePassedOnPriorityRecognizableDesktop++;
      nativePassedOnRecognizableIds.push(entry.id);
    }
  }

  return {
    nativeDenominator: nativeReport.journeys.length,
    nativePassed: nativeReport.journeys.filter((j) => j.status === "passed").length,
    headlessDenominator: rawSites.length,
    headlessRecognizableDesktop,
    matchedSiteCount,
    nativePassedOnRecognizableDesktop,
    nativePassedOnPriorityRecognizableDesktop,
    nativePassedOnRecognizableIds,
  };
}
