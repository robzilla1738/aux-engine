// Schema, strict boundary loader, and summarizer for native ae-shell journey reports.
// Always keeps native window verification results strictly separate from headless PNG metrics.

import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
  type JsonObject,
} from "./json-schema.ts";

export const NATIVE_JOURNEY_REPORT_SCHEMA = "aux-engine/native-journey-report@1";

export type NativeJourneyStatus = "passed" | "failed" | "blocked-external";

export interface NativeViewportSpec {
  width: number;
  height: number;
  dpr: number;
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
}

export interface NativeJourneyReport {
  schema: typeof NATIVE_JOURNEY_REPORT_SCHEMA;
  runLabel: string;
  generatedAt: string;
  engineSha: string;
  shellTarget: string;
  chromeVersion: string;
  viewport: NativeViewportSpec;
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

function parseNativeStatus(raw: string, context: string): NativeJourneyStatus {
  if (raw === "passed" || raw === "failed" || raw === "blocked-external") {
    return raw;
  }
  throw new Error(`${context}: invalid status '${raw}'`);
}

export function parseNativeJourneyReport(root: JsonObject, context = "native-report"): NativeJourneyReport {
  const schema = asString(root.schema, `${context}.schema`);
  if (schema !== NATIVE_JOURNEY_REPORT_SCHEMA) {
    throw new Error(`${context}: expected schema '${NATIVE_JOURNEY_REPORT_SCHEMA}', got '${schema}'`);
  }
  const vpObj = asObject(root.viewport, `${context}.viewport`);
  const rawJourneys = asArray(root.journeys, `${context}.journeys`);
  const journeys: NativeJourneyEntry[] = rawJourneys.map((item, idx) => {
    const obj = asObject(item, `${context}.journeys[${idx}]`);
    return {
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
  });

  return {
    schema: NATIVE_JOURNEY_REPORT_SCHEMA,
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
      if (parsed.schema !== NATIVE_JOURNEY_REPORT_SCHEMA) continue;
      reports.push(parseNativeJourneyReport(parsed, file));
    } catch {
      // Non-native evidence JSON files are skipped cleanly.
    }
  }
  return reports;
}

export function summarizeNativeJourneyReport(report: NativeJourneyReport): NativeJourneySummary {
  const rows = report.journeys;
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
    zeroScriptErrorsCount: rows.filter((r) => r.renderOk && r.scriptErrors === 0 && !r.crashed && !r.timedOut).length,
    navigationOkCount: rows.filter((r) => r.navigationOk).length,
    inputOkCount: rows.filter((r) => r.inputOk).length,
    crashes: rows.filter((r) => r.crashed).length,
    timeouts: rows.filter((r) => r.timedOut).length,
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
    const rec = asBoolean(desktop.recognizablyCorrect, `headless.sites[${i}].desktop.recognizablyCorrect`);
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
