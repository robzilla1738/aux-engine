// Self-contained local HTML dashboard generator for Aux Engine Compatibility Lab.
// Renders dual-series (v1-legacy + v2-task-based) scoring, full multi-wave progression,
// explicit before/after screenshot pairs, regressions/losses, site-level native vs headless
// task parity, failure category breakdown, timings + perf/RSS, exact engine/report SHAs,
// and copyable reproduction commands.

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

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
} from "./json-schema.ts";
import {
  loadNativeJourneyReportsFromDir,
  NATIVE_JOURNEY_REPORT_SCHEMA,
  summarizeNativeJourneyReport,
  type NativeJourneyReport,
} from "./native-report.ts";
import type {
  CorpusSummaryMetrics,
  RootCauseCluster,
  SiteEvaluation,
  ViewportEvaluation,
} from "./scoring.ts";
import {
  buildDualSeriesFromLive,
  LEGACY_SCORING_VERSION,
  rescoreCompactEvidence,
  TASK_SCORING_VERSION,
  type DenominatorTaskMetrics,
  type TaskBasedSummaryMetrics,
} from "./task-scoring.ts";

export interface WaveSiteCompact {
  id: string;
  priority: boolean;
  networkAvailable: boolean;
  botChallengeOrAuthWall: boolean;
  meaningfulDesktop: boolean;
  recognizableDesktop: boolean;
  readyDesktop: boolean;
  interactiveUsability: string;
  visualFidelityDesktop: number;
  visualFidelityNarrow: number;
  auxFailureCategory: string;
  auxFailureSignature: string;
  auxElapsedMs: number;
  chromeElapsedMs: number;
  scriptsExecuted: number;
  scriptErrors: number;
  crashed: boolean;
  timedOut: boolean;
  ssim: number;
  quadrantCoverageRatio: number;
}

export interface TrendPoint {
  label: string;
  reportFile: string;
  timestamp: string;
  engineSha: string;
  chromeVersion: string;
  meaningfulDesktop: number;
  recognizableDesktop: number;
  strongFidelityDesktop: number;
  priorityRecognizableDesktop: number;
  priorityStrongDesktop: number;
  totalSites: number;
  reachableSites: number;
  meanFidelityDesktop: number;
  legacyReadyDesktop: number;
  v2FunctionalProbeDesktop: number;
  timeouts: number;
  crashes: number;
  sitesById: Map<string, WaveSiteCompact>;
}

export interface WaveTransitionRow {
  fromLabel: string;
  toLabel: string;
  intersectionReachable: number;
  recFromOnIntersection: number;
  recToOnIntersection: number;
  recGained: number;
  recLost: number;
  readyFromOnIntersection: number;
  readyToOnIntersection: number;
  readyGained: number;
  readyLost: number;
}

export interface WaveRegressionRow {
  id: string;
  priority: boolean;
  fromLabel: string;
  toLabel: string;
  kinds: string[];
  prevFidelityDesktop: number;
  currFidelityDesktop: number;
  deltaFidelityDesktop: number;
  currStatusDetail: string;
}

export interface FailureCategoryRow {
  category: string;
  count: number;
  priorityCount: number;
  sampleSites: string[];
}

export interface TimingSummary {
  count: number;
  minMs: number;
  p50Ms: number;
  p90Ms: number;
  maxMs: number;
  meanMs: number;
}

export interface ScreenshotPair {
  id: string;
  label: string;
  beforeLabel: string;
  beforePath: string;
  afterLabel: string;
  afterPath: string;
  caption: string;
}

export interface ReproCommandEntry {
  label: string;
  command: string;
}

export interface DashboardRenderOptions {
  engineSha?: string;
  reportPath?: string;
  screenshotPairs?: ScreenshotPair[];
  reproCommands?: ReproCommandEntry[];
}

interface PerfRssTargetRow {
  target: string;
  auxWarmMedianMs: number;
  chromeWarmMedianMs: number;
  auxPeakRssMb: number;
  chromeProcessTreeRssMb: number;
  auxVsChromeTreeRssPct: number;
}

interface PerfRssSnapshot {
  file: string;
  engineSha: string;
  chromeVersion: string;
  generatedAt: string;
  targets: PerfRssTargetRow[];
  stressServeSucceeded: number;
  stressServeTotal: number;
  stressServeOpsPerSec: number;
  stressNavSucceeded: number;
  stressNavTotal: number;
  stressCrashes: number;
}

export interface BaselineSiteSnapshot {
  id: string;
  overallStatus: string;
  combinedVisualFidelity: number;
  meaningfulDesktop: boolean;
  recognizableDesktop: boolean;
}

export interface BaselineComparison {
  label: string;
  meaningfulDesktop: number;
  recognizableDesktop: number;
  meanFidelityDesktop: number;
  timeouts: number;
  sitesById: Map<string, BaselineSiteSnapshot>;
}

export function loadBaselineComparison(path: string): BaselineComparison | null {
  if (!path || !existsSync(path)) return null;
  try {
    const parsed = asObject(parseJsonValue(readFileSync(path, "utf8"), path), path);
    const label = asString(parsed.runLabel, "runLabel");
    const metrics = asObject(parsed.metrics, "metrics");
    const rawSites = asArray(parsed.sites, "sites");
    const sitesById = new Map<string, BaselineSiteSnapshot>();
    for (const item of rawSites) {
      const s = asObject(item, "baseline.site");
      const desk = asObject(s.desktop, "baseline.site.desktop");
      const id = asString(s.id, "baseline.site.id");
      sitesById.set(id, {
        id,
        overallStatus: asString(s.overallStatus, "baseline.site.overallStatus"),
        combinedVisualFidelity: asNumber(s.combinedVisualFidelity, "baseline.site.combinedVisualFidelity"),
        meaningfulDesktop: desk.meaningfulRender === true,
        recognizableDesktop: desk.recognizablyCorrect === true,
      });
    }
    return {
      label,
      meaningfulDesktop: optionalNumber(metrics, "meaningfulRendersDesktop", 0),
      recognizableDesktop: optionalNumber(metrics, "recognizablyCorrectDesktop", 0),
      meanFidelityDesktop: optionalNumber(metrics, "meanVisualFidelityDesktop", 0),
      timeouts: optionalNumber(metrics, "timeouts", 0),
      sitesById,
    };
  } catch {
    return null;
  }
}

function escapeHtml(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function relMedia(fromDir: string, targetPath: string): string {
  if (!targetPath || !existsSync(targetPath)) return "";
  return relative(fromDir, targetPath).replaceAll("\\", "/");
}

function pct(n: number, d: number): string {
  return d > 0 ? `${((n / d) * 100).toFixed(1)}%` : "0.0%";
}

function formatSignedDelta(delta: number, digits = 0): string {
  const fixed = delta.toFixed(digits);
  return delta > 0 ? `+${fixed}` : fixed;
}

function formatMs(ms: number): string {
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)}s`;
  return `${Math.round(ms)}ms`;
}

function statusRank(status: string): number {
  if (status === "recognizably-correct") return 4;
  if (status === "meaningful-degraded") return 3;
  if (status === "non-meaningful-png") return 2;
  if (status === "challenge-blocked") return 1;
  return 0;
}

function parseCompactSitesMap(raw: JsonObject): Map<string, WaveSiteCompact> {
  const map = new Map<string, WaveSiteCompact>();
  const rawSites = asArray(raw.sites, "sites");
  for (const item of rawSites) {
    const s = asObject(item, "site");
    const d = asObject(s.desktop, "site.desktop");
    const n = s.narrow !== undefined && s.narrow !== null ? asObject(s.narrow, "site.narrow") : null;
    const tel =
      d.auxTelemetry !== undefined && d.auxTelemetry !== null
        ? asObject(d.auxTelemetry, "desktop.auxTelemetry")
        : null;
    const id = asString(s.id, "site.id");
    const failCat = optionalString(d, "auxFailureCategory", "none");
    const failSig = optionalString(d, "auxFailureSignature", "");
    const interactiveUsability = asString(d.interactiveUsability, "desktop.interactiveUsability");
    map.set(id, {
      id,
      priority: optionalBoolean(s, "priority", false),
      networkAvailable: asBoolean(d.networkAvailable, "desktop.networkAvailable"),
      botChallengeOrAuthWall: optionalBoolean(d, "botChallengeOrAuthWall", false),
      meaningfulDesktop: asBoolean(d.meaningfulRender, "desktop.meaningfulRender"),
      recognizableDesktop: asBoolean(d.recognizablyCorrect, "desktop.recognizablyCorrect"),
      readyDesktop: interactiveUsability === "headlessly-ready",
      interactiveUsability,
      visualFidelityDesktop: optionalNumber(d, "visualFidelityScore", 0),
      visualFidelityNarrow: n ? optionalNumber(n, "visualFidelityScore", 0) : 0,
      auxFailureCategory: failCat,
      auxFailureSignature: failSig,
      auxElapsedMs: optionalNumber(d, "auxElapsedMs", 0),
      chromeElapsedMs: optionalNumber(d, "chromeElapsedMs", 0),
      scriptsExecuted: tel ? optionalNumber(tel, "scriptsExecuted", 0) : 0,
      scriptErrors: tel ? optionalNumber(tel, "scriptErrors", 0) : 0,
      crashed: failCat === "crash",
      timedOut: failCat === "engine-timeout" || failCat === "network-timeout" || failSig.includes("timeout"),
      ssim: optionalNumber(d, "ssim", 0),
      quadrantCoverageRatio: optionalNumber(d, "quadrantCoverageRatio", 0),
    });
  }
  return map;
}

export function siteEvaluationsToCompact(results: SiteEvaluation[]): WaveSiteCompact[] {
  const rows: WaveSiteCompact[] = [];
  for (const r of results) {
    const d = r.desktop;
    const tel = d.aux.telemetry;
    rows.push({
      id: r.site.id,
      priority: r.site.priority,
      networkAvailable: d.networkAvailable,
      botChallengeOrAuthWall: d.botChallengeOrAuthWall,
      meaningfulDesktop: d.meaningfulRender,
      recognizableDesktop: d.recognizablyCorrect,
      readyDesktop: d.interactiveUsability === "headlessly-ready",
      interactiveUsability: d.interactiveUsability,
      visualFidelityDesktop: d.visualFidelityScore,
      visualFidelityNarrow: r.narrow.visualFidelityScore,
      auxFailureCategory: d.aux.failureCategory,
      auxFailureSignature: d.aux.failureSignature,
      auxElapsedMs: d.aux.elapsedMs,
      chromeElapsedMs: d.chrome.elapsedMs,
      scriptsExecuted: tel?.scriptsExecuted ?? 0,
      scriptErrors: tel?.scriptErrors ?? 0,
      crashed: d.aux.crashed,
      timedOut: d.aux.timedOut || d.aux.failureCategory === "engine-timeout" || d.aux.failureCategory === "network-timeout",
      ssim: d.comparison?.ssim ?? 0,
      quadrantCoverageRatio: d.comparison?.quadrantCoverageRatio ?? 0,
    });
  }
  return rows;
}

function isOrderedWave100(point: TrendPoint): boolean {
  if (point.totalSites !== 100) return false;
  return (
    point.label.startsWith("baseline-100-clean") ||
    /^wave\d+-100/.test(point.label) ||
    /^rc\d*-100/.test(point.label)
  );
}

function waveSortOrder(label: string): number {
  if (label.startsWith("baseline-100-clean")) return 0;
  if (label.startsWith("baseline-100")) return 1;
  const waveMatch = /^wave(\d+)-100/.exec(label);
  if (waveMatch) return 10 + Number(waveMatch[1]);
  const rcMatch = /^rc(\d*)-100/.exec(label);
  if (rcMatch) return 500 + (rcMatch[1] ? Number(rcMatch[1]) : 0);
  return 999;
}

export function loadHistoryTrends(evidenceDir: string): TrendPoint[] {
  if (!existsSync(evidenceDir)) return [];
  const files = readdirSync(evidenceDir)
    .filter((name) => name.endsWith(".json") && name !== "corpus-100.json" && name !== "journeys-100.json")
    .toSorted();
  const points: TrendPoint[] = [];
  for (const file of files) {
    try {
      const parsed = asObject(
        parseJsonValue(readFileSync(join(evidenceDir, file), "utf8"), file),
        file,
      );
      if (parsed.schema !== "aux-engine/compat-lab-report@1") continue;
      if (parsed.metrics === undefined || parsed.metrics === null) continue;
      const dual = rescoreCompactEvidence(parsed);
      const legacy = dual.legacyMetrics;
      const v2 = dual.taskBasedMetrics;
      points.push({
        label: file.replace(/\.json$/, ""),
        reportFile: file,
        timestamp: optionalString(parsed, "generatedAt", ""),
        engineSha: optionalString(parsed, "engineSha", ""),
        chromeVersion: optionalString(parsed, "chromeVersion", ""),
        meaningfulDesktop: legacy.meaningfulRendersDesktop,
        recognizableDesktop: legacy.recognizablyCorrectDesktop,
        strongFidelityDesktop: v2.allSites.strongFidelityDesktop,
        priorityRecognizableDesktop: legacy.priorityRecognizableDesktop,
        priorityStrongDesktop: v2.priority.strongFidelityDesktop,
        totalSites: legacy.totalSites,
        reachableSites: v2.matchedReachable.denominator,
        meanFidelityDesktop: legacy.meanVisualFidelityDesktop,
        legacyReadyDesktop: legacy.interactionReadyDesktop,
        v2FunctionalProbeDesktop: v2.allSites.interactionFunctionalDesktop,
        timeouts: legacy.timeouts,
        crashes: legacy.crashes,
        sitesById: parseCompactSitesMap(parsed),
      });
    } catch {
      // Skip non-compat-lab summary JSON files cleanly.
    }
  }
  return points.toSorted((a, b) => {
    const orderDiff = waveSortOrder(a.label) - waveSortOrder(b.label);
    if (orderDiff !== 0) return orderDiff;
    return a.timestamp.localeCompare(b.timestamp);
  });
}

function loadLatestPerfRssSnapshot(evidenceDir: string): PerfRssSnapshot | null {
  if (!existsSync(evidenceDir)) return null;
  const files = readdirSync(evidenceDir)
    .filter((name) => name.startsWith("perf-rss-") && name.endsWith(".json"))
    .toSorted();
  let latest: PerfRssSnapshot | null = null;
  for (const file of files) {
    try {
      const parsed = asObject(
        parseJsonValue(readFileSync(join(evidenceDir, file), "utf8"), file),
        file,
      );
      if (parsed.schema !== "aux-engine/preview-perf-rss-report@1") continue;
      const rawTargets = asArray(parsed.targetBenchmarks, "targetBenchmarks");
      const targets: PerfRssTargetRow[] = [];
      for (const item of rawTargets) {
        const t = asObject(item, "targetBenchmark");
        targets.push({
          target: asString(t.target, "target"),
          auxWarmMedianMs: optionalNumber(t, "auxWarmMedianMs", 0),
          chromeWarmMedianMs: optionalNumber(t, "chromeWarmMedianMs", 0),
          auxPeakRssMb: optionalNumber(t, "auxPeakRssMb", 0),
          chromeProcessTreeRssMb: optionalNumber(t, "chromeProcessTreeRssMb", 0),
          auxVsChromeTreeRssPct: optionalNumber(t, "auxVsChromeTreeRssPct", 0),
        });
      }
      const stress = asObject(parsed.stability500OpStress, "stability500OpStress");
      const snap: PerfRssSnapshot = {
        file,
        engineSha: optionalString(parsed, "engineSha", ""),
        chromeVersion: optionalString(parsed, "chromeVersion", ""),
        generatedAt: optionalString(parsed, "generatedAt", ""),
        targets,
        stressServeSucceeded: optionalNumber(stress, "serveOpsSucceeded", 0),
        stressServeTotal: optionalNumber(stress, "serveOpsTotal", 0),
        stressServeOpsPerSec: optionalNumber(stress, "serveOpsPerSec", 0),
        stressNavSucceeded: optionalNumber(stress, "navRendersSucceeded", 0),
        stressNavTotal: optionalNumber(stress, "navRendersTotal", 0),
        stressCrashes: optionalNumber(stress, "crashes", 0),
      };
      if (!latest || snap.generatedAt.localeCompare(latest.generatedAt) >= 0) {
        latest = snap;
      }
    } catch {
      // Skip unreadable perf snapshots cleanly.
    }
  }
  return latest;
}

export function buildWaveTransitions(trends: TrendPoint[]): WaveTransitionRow[] {
  const waves = trends
    .filter((t) => isOrderedWave100(t))
    .toSorted((a, b) => waveSortOrder(a.label) - waveSortOrder(b.label));
  const rows: WaveTransitionRow[] = [];
  for (let i = 1; i < waves.length; i++) {
    const prev = waves[i - 1];
    const curr = waves[i];
    let intersectionReachable = 0;
    let recFromOnIntersection = 0;
    let recToOnIntersection = 0;
    let recGained = 0;
    let recLost = 0;
    let readyFromOnIntersection = 0;
    let readyToOnIntersection = 0;
    let readyGained = 0;
    let readyLost = 0;

    for (const [id, currSite] of curr.sitesById.entries()) {
      const prevSite = prev.sitesById.get(id);
      if (!prevSite) continue;
      if (!prevSite.recognizableDesktop && currSite.recognizableDesktop) recGained++;
      if (prevSite.recognizableDesktop && !currSite.recognizableDesktop) recLost++;
      if (!prevSite.readyDesktop && currSite.readyDesktop) readyGained++;
      if (prevSite.readyDesktop && !currSite.readyDesktop) readyLost++;
      if (prevSite.networkAvailable && currSite.networkAvailable) {
        intersectionReachable++;
        if (prevSite.recognizableDesktop) recFromOnIntersection++;
        if (currSite.recognizableDesktop) recToOnIntersection++;
        if (prevSite.readyDesktop) readyFromOnIntersection++;
        if (currSite.readyDesktop) readyToOnIntersection++;
      }
    }

    rows.push({
      fromLabel: prev.label,
      toLabel: curr.label,
      intersectionReachable,
      recFromOnIntersection,
      recToOnIntersection,
      recGained,
      recLost,
      readyFromOnIntersection,
      readyToOnIntersection,
      readyGained,
      readyLost,
    });
  }
  return rows;
}

export function computeWaveRegressions(
  prev: TrendPoint,
  curr: TrendPoint,
): WaveRegressionRow[] {
  const regressions: WaveRegressionRow[] = [];
  for (const [id, currSite] of curr.sitesById.entries()) {
    const prevSite = prev.sitesById.get(id);
    if (!prevSite) continue;
    const kinds: string[] = [];
    if (prevSite.recognizableDesktop && !currSite.recognizableDesktop) {
      kinds.push("lost-recognizable");
    }
    if (prevSite.readyDesktop && !currSite.readyDesktop) {
      kinds.push("lost-ready");
    }
    const deltaFid = currSite.visualFidelityDesktop - prevSite.visualFidelityDesktop;
    if (prevSite.networkAvailable && currSite.networkAvailable && deltaFid <= -5) {
      kinds.push("fidelity-drop");
    }
    if (kinds.length === 0) continue;

    const detailParts: string[] = [];
    if (currSite.timedOut) {
      detailParts.push(currSite.auxFailureSignature || currSite.auxFailureCategory);
    } else if (currSite.botChallengeOrAuthWall || !currSite.networkAvailable) {
      detailParts.push("external-gate");
    } else if (!currSite.meaningfulDesktop) {
      detailParts.push("non-meaningful");
    } else {
      detailParts.push(currSite.interactiveUsability);
    }
    if (currSite.scriptErrors > 0) {
      detailParts.push(`err=${currSite.scriptErrors}/${currSite.scriptsExecuted}`);
    }

    regressions.push({
      id,
      priority: currSite.priority || prevSite.priority,
      fromLabel: prev.label,
      toLabel: curr.label,
      kinds,
      prevFidelityDesktop: prevSite.visualFidelityDesktop,
      currFidelityDesktop: currSite.visualFidelityDesktop,
      deltaFidelityDesktop: Number(deltaFid.toFixed(1)),
      currStatusDetail: detailParts.join(" · "),
    });
  }

  return regressions.toSorted((a, b) => {
    const aRec = a.kinds.includes("lost-recognizable") ? 0 : 1;
    const bRec = b.kinds.includes("lost-recognizable") ? 0 : 1;
    if (aRec !== bRec) return aRec - bRec;
    if (a.priority !== b.priority) return a.priority ? -1 : 1;
    return a.deltaFidelityDesktop - b.deltaFidelityDesktop;
  });
}

function classifyFailureCategory(site: WaveSiteCompact): string {
  if (site.crashed) return "process-crash";
  if (site.botChallengeOrAuthWall || !site.networkAvailable) return "challenge-or-auth-wall";
  if (site.auxFailureCategory === "network-timeout" || site.auxFailureCategory === "transport") {
    return "network-timeout-or-transport";
  }
  if (site.timedOut || site.auxFailureCategory === "engine-timeout") return "engine-timeout";
  if (site.recognizableDesktop) return "recognizably-correct";
  if (!site.meaningfulDesktop) return "blank-or-non-meaningful";
  if (site.visualFidelityDesktop >= 52) return "single-metric-near-miss";
  return "degraded-layout-or-js";
}

export function summarizeFailureCategories(sites: WaveSiteCompact[]): FailureCategoryRow[] {
  const order = [
    "recognizably-correct",
    "single-metric-near-miss",
    "degraded-layout-or-js",
    "blank-or-non-meaningful",
    "engine-timeout",
    "network-timeout-or-transport",
    "challenge-or-auth-wall",
    "process-crash",
  ];
  const buckets = new Map<string, { count: number; priorityCount: number; sampleSites: string[] }>();
  for (const cat of order) {
    buckets.set(cat, { count: 0, priorityCount: 0, sampleSites: [] });
  }
  for (const site of sites) {
    const cat = classifyFailureCategory(site);
    const entry = buckets.get(cat) ?? { count: 0, priorityCount: 0, sampleSites: [] };
    entry.count++;
    if (site.priority) entry.priorityCount++;
    if (entry.sampleSites.length < 8) entry.sampleSites.push(site.id);
    buckets.set(cat, entry);
  }
  const rows: FailureCategoryRow[] = [];
  for (const cat of order) {
    const entry = buckets.get(cat);
    if (!entry) continue;
    rows.push({
      category: cat,
      count: entry.count,
      priorityCount: entry.priorityCount,
      sampleSites: entry.sampleSites,
    });
  }
  return rows;
}

export function computeTimingSummary(valuesMs: number[]): TimingSummary {
  const valid = valuesMs.filter((v) => Number.isFinite(v) && v > 0).toSorted((a, b) => a - b);
  if (valid.length === 0) {
    return { count: 0, minMs: 0, p50Ms: 0, p90Ms: 0, maxMs: 0, meanMs: 0 };
  }
  let sum = 0;
  for (const v of valid) sum += v;
  const p50Idx = Math.min(valid.length - 1, Math.floor((valid.length - 1) * 0.5));
  const p90Idx = Math.min(valid.length - 1, Math.floor((valid.length - 1) * 0.9));
  return {
    count: valid.length,
    minMs: Math.round(valid[0]),
    p50Ms: Math.round(valid[p50Idx]),
    p90Ms: Math.round(valid[p90Idx]),
    maxMs: Math.round(valid[valid.length - 1]),
    meanMs: Math.round(sum / valid.length),
  };
}

function renderCopyButton(command: string): string {
  return `<button type="button" class="copy-btn" data-cmd="${escapeHtml(command)}" onclick="copyCmd(this)">Copy</button>`;
}

function renderDualSeriesRow(label: string, slice: DenominatorTaskMetrics): string {
  const d = slice.denominator;
  return `
      <tr>
        <td><b>${escapeHtml(label)}</b></td>
        <td class="num">${d}</td>
        <td class="num">${slice.meaningfulDesktop} / ${d} (${pct(slice.meaningfulDesktop, d)})</td>
        <td class="num">${slice.recognizableDesktop} / ${d} (${pct(slice.recognizableDesktop, d)})</td>
        <td class="num">${slice.strongFidelityDesktop} / ${d}</td>
        <td class="num">${slice.meanFidelityDesktop.toFixed(1)}</td>
        <td class="num">${slice.interactionFunctionalDesktop} / ${d}</td>
        <td class="num">${slice.interactionStrictZeroErrorsDesktop} / ${d}</td>
        <td class="num">${slice.runtimeZeroErrors} / ${d}</td>
      </tr>`;
}

function renderNativeSection(
  nativeReports: NativeJourneyReport[],
  headlessResults: SiteEvaluation[],
  fallbackHeadlessById: Map<string, WaveSiteCompact>,
): string {
  if (nativeReports.length === 0) {
    return `
  <h2>Native Window Verification (ae-shell — Separate from Headless)</h2>
  <div class="subtitle">
    No native journey reports (<code>${NATIVE_JOURNEY_REPORT_SCHEMA}</code>) found yet in <code>evidence/compat-lab/</code>.
    Native window journeys are always tracked separately from headless <code>ae-shell-headless</code> scores.
  </div>`;
  }

  const headlessCompactById = new Map<string, WaveSiteCompact>();
  for (const [id, site] of fallbackHeadlessById.entries()) {
    headlessCompactById.set(id, site);
  }
  for (const site of siteEvaluationsToCompact(headlessResults)) {
    headlessCompactById.set(site.id, site);
  }

  const summaryRows = nativeReports
    .map((report) => {
      const s = summarizeNativeJourneyReport(report);
      const passedOnRec = report.journeys.filter((j) => {
        if (j.status !== "passed") return false;
        const h = headlessCompactById.get(j.id);
        return h !== undefined && h.recognizableDesktop;
      }).length;
      const priPassedOnRec = report.journeys.filter((j) => {
        if (j.status !== "passed") return false;
        const h = headlessCompactById.get(j.id);
        return h !== undefined && h.recognizableDesktop && (j.priority || h.priority);
      }).length;
      return `
      <tr>
        <td><b>${escapeHtml(report.runLabel)}</b></td>
        <td><code>${escapeHtml(report.engineSha)}</code><br><span class="muted">${escapeHtml(report.shellTarget)} · Chrome ${escapeHtml(report.chromeVersion || "n/a")}</span></td>
        <td class="num">${s.allPassed} / ${s.allDenominator}</td>
        <td class="num">${s.matchedReachablePassed} / ${s.matchedReachableDenominator} (${s.matchedReachablePassRatePct.toFixed(1)}%)</td>
        <td class="num">${headlessCompactById.size > 0 ? `${passedOnRec} / ${s.allDenominator} (${priPassedOnRec} prio)` : "n/a"}</td>
        <td class="num">${s.zeroScriptErrorsCount} / ${s.allDenominator}</td>
        <td class="num">${s.navigationOkCount} / ${s.allDenominator}</td>
        <td class="num">${s.inputOkCount} / ${s.allDenominator}</td>
        <td class="num">${s.crashes} / ${s.timeouts}</td>
      </tr>`;
    })
    .join("\n");

  const latest = nativeReports[nativeReports.length - 1];
  const parityRows = latest.journeys
    .map((n) => {
      const h = headlessCompactById.get(n.id);
      const nativeBadge =
        n.status === "passed"
          ? '<span class="badge badge-pass">passed</span>'
          : n.status === "blocked-external"
            ? '<span class="badge badge-gate">blocked-external</span>'
            : '<span class="badge badge-fail">failed</span>';
      const hSummary = h
        ? `${h.recognizableDesktop ? "recognizable" : h.meaningfulDesktop ? "degraded" : "non-meaningful"} · fid=${h.visualFidelityDesktop.toFixed(1)} · ${h.interactiveUsability} · scripts=${h.scriptsExecuted} (err=${h.scriptErrors}) · ${formatMs(h.auxElapsedMs)}`
        : "not in headless snapshot";
      const overlapBadge =
        n.status === "passed" && h?.recognizableDesktop
          ? '<span class="badge badge-pass">Verified on Recognizable</span>'
          : n.status === "passed"
            ? '<span class="badge badge-warn">Native Pass (Headless &lt; Rec)</span>'
            : '<span class="cat-tag">no overlap</span>';
      const scriptParity = h
        ? h.scriptErrors === n.scriptErrors && h.scriptsExecuted === n.scriptsExecuted
          ? '<span class="badge badge-pass">Parity</span>'
          : `<span class="badge badge-warn">Δ scripts=${formatSignedDelta(n.scriptsExecuted - h.scriptsExecuted)}, err=${formatSignedDelta(n.scriptErrors - h.scriptErrors)}</span>`
        : '<span class="cat-tag">n/a</span>';
      return `
      <tr>
        <td><b>${escapeHtml(n.id)}</b>${n.priority ? ' <span class="prio-tag">PRIORITY</span>' : ""}</td>
        <td>${nativeBadge} · render=${n.renderOk ? "ok" : "fail"} · nav=${n.navigationOk ? "ok" : "fail"} · input=${n.inputOk ? "ok" : "fail"}</td>
        <td class="num">${n.scriptsExecuted} / ${n.scriptErrors} · ${formatMs(n.elapsedMs)}</td>
        <td>${escapeHtml(hSummary)}</td>
        <td>${overlapBadge} ${scriptParity}</td>
        <td>${escapeHtml(n.detail)}</td>
      </tr>`;
    })
    .join("\n");

  return `
  <h2>Native Window Verification (ae-shell — Reported Separately from Headless)</h2>
  <table>
    <thead>
      <tr>
        <th>Native Run</th>
        <th>Exact Engine SHA / Target</th>
        <th class="num">All Passed</th>
        <th class="num">Matched Reachable</th>
        <th class="num">Passed on Recognizable</th>
        <th class="num">Zero Script Err</th>
        <th class="num">Nav OK</th>
        <th class="num">Input OK</th>
        <th class="num">Crashes / TO</th>
      </tr>
    </thead>
    <tbody>${summaryRows}</tbody>
  </table>
  <h3>Site-Level Native vs Headless Task Table (${escapeHtml(latest.runLabel)})</h3>
  <table>
    <thead>
      <tr>
        <th>Site</th>
        <th>Native Window Task (ae-shell)</th>
        <th class="num">Native Scripts / Err / Time</th>
        <th>Headless Desktop Result (ae-shell-headless)</th>
        <th>Overlap &amp; Script Parity</th>
        <th>Detail</th>
      </tr>
    </thead>
    <tbody>${parityRows}</tbody>
  </table>`;
}

function renderScreenshotPairsSection(
  outDir: string,
  explicitPairs: ScreenshotPair[],
  results: SiteEvaluation[],
): string {
  const pairs: ScreenshotPair[] = [];
  for (const p of explicitPairs) {
    pairs.push(p);
  }
  if (pairs.length === 0 && results.length > 0) {
    const candidates = results
      .filter((r) => r.desktop.chrome.screenshotPath && r.desktop.aux.screenshotPath)
      .toSorted(
        (a, b) =>
          Number(b.site.priority) - Number(a.site.priority) ||
          b.desktop.visualFidelityScore - a.desktop.visualFidelityScore,
      )
      .slice(0, 6);
    for (const c of candidates) {
      pairs.push({
        id: c.site.id,
        label: `${c.site.id} (${c.site.url})`,
        beforeLabel: `Before / Oracle: Chrome for Testing (${c.desktop.chrome.elapsedMs}ms)`,
        beforePath: c.desktop.chrome.screenshotPath,
        afterLabel: `After / Current: Aux Engine (Fidelity ${c.desktop.visualFidelityScore.toFixed(1)}, ${c.desktop.aux.elapsedMs}ms)`,
        afterPath: c.desktop.aux.screenshotPath,
        caption: `Desktop 1280x800 · SSIM ${c.desktop.comparison ? c.desktop.comparison.ssim.toFixed(3) : "n/a"} · Status ${c.overallStatus}`,
      });
    }
  }
  if (pairs.length === 0) return "";

  const cards = pairs
    .map((p) => {
      const beforeRel = relMedia(outDir, p.beforePath);
      const afterRel = relMedia(outDir, p.afterPath);
      return `
      <div class="pair-card">
        <div class="vp-head">
          <strong>${escapeHtml(p.label)}</strong>
          <span class="muted">${escapeHtml(p.caption)}</span>
        </div>
        <div class="pair-grid">
          <div class="img-box">
            <div class="img-label">${escapeHtml(p.beforeLabel)}</div>
            ${beforeRel ? `<img loading="lazy" src="${escapeHtml(beforeRel)}" alt="Before ${escapeHtml(p.id)}">` : `<div class="img-missing">Missing image (${escapeHtml(p.beforePath || "none")})</div>`}
          </div>
          <div class="img-box">
            <div class="img-label">${escapeHtml(p.afterLabel)}</div>
            ${afterRel ? `<img loading="lazy" src="${escapeHtml(afterRel)}" alt="After ${escapeHtml(p.id)}">` : `<div class="img-missing">Missing image (${escapeHtml(p.afterPath || "none")})</div>`}
          </div>
        </div>
      </div>`;
    })
    .join("\n");

  return `
  <h2>Explicit Before / After Visual Comparison Pairs</h2>
  <div class="pair-list">${cards}</div>`;
}

function renderRegressionsSection(
  regressions: WaveRegressionRow[],
  latestTransition: WaveTransitionRow | null,
): string {
  if (!latestTransition) return "";
  const rows = regressions
    .map(
      (r) => `
      <tr>
        <td><b>${escapeHtml(r.id)}</b>${r.priority ? ' <span class="prio-tag">PRIORITY</span>' : ""}</td>
        <td>${r.kinds.map((k) => `<span class="badge badge-fail">${escapeHtml(k)}</span>`).join(" ")}</td>
        <td class="num">${r.prevFidelityDesktop.toFixed(1)} → ${r.currFidelityDesktop.toFixed(1)} (${formatSignedDelta(r.deltaFidelityDesktop, 1)})</td>
        <td>${escapeHtml(r.currStatusDetail)}</td>
      </tr>`,
    )
    .join("\n");

  return `
  <h2>Regressions &amp; Losses (${escapeHtml(latestTransition.fromLabel)} → ${escapeHtml(latestTransition.toLabel)})</h2>
  <div class="subtitle">
    Explicitly surfacing every lost pass and &ge;5pt desktop fidelity drop:
    Recognizable <b>+${latestTransition.recGained} / -${latestTransition.recLost}</b> ·
    v1 Strict Ready <b>+${latestTransition.readyGained} / -${latestTransition.readyLost}</b> ·
    Total flagged regressions: <b>${regressions.length}</b>.
  </div>
  <table>
    <thead>
      <tr>
        <th>Site</th>
        <th>Regression Kind</th>
        <th class="num">Desktop Fidelity (Prev → Curr)</th>
        <th>Observed Status / Failure</th>
      </tr>
    </thead>
    <tbody>
      ${rows || '<tr><td colspan="4">Zero regressions recorded between the last two waves.</td></tr>'}
    </tbody>
  </table>`;
}

function renderFailureCategorySection(
  categories: FailureCategoryRow[],
  totalSites: number,
): string {
  if (totalSites === 0) return "";
  const rows = categories
    .map(
      (c) => `
      <tr>
        <td><code>${escapeHtml(c.category)}</code></td>
        <td class="num"><b>${c.count}</b></td>
        <td class="num">${pct(c.count, totalSites)}</td>
        <td class="num">${c.priorityCount}</td>
        <td>${escapeHtml(c.sampleSites.join(", ") || "—")}</td>
      </tr>`,
    )
    .join("\n");

  return `
  <h2>Failure Category Breakdown (All ${totalSites} Sites)</h2>
  <table>
    <thead>
      <tr>
        <th>Category</th>
        <th class="num">Sites</th>
        <th class="num">Share</th>
        <th class="num">Priority-20</th>
        <th>Sample Sites</th>
      </tr>
    </thead>
    <tbody>${rows}</tbody>
  </table>`;
}

function renderTimingsAndPerfSection(
  compactSites: WaveSiteCompact[],
  nativeReports: NativeJourneyReport[],
  perfSnap: PerfRssSnapshot | null,
): string {
  const auxTiming = computeTimingSummary(compactSites.map((s) => s.auxElapsedMs));
  const chromeTiming = computeTimingSummary(compactSites.map((s) => s.chromeElapsedMs));
  const latestNative = nativeReports.length > 0 ? nativeReports[nativeReports.length - 1] : null;
  const nativeTiming = latestNative
    ? computeTimingSummary(latestNative.journeys.map((j) => j.elapsedMs))
    : computeTimingSummary([]);

  const timingRows = [
    { label: "Aux Engine Headless (Desktop)", t: auxTiming },
    { label: "Chrome for Testing Oracle (Desktop)", t: chromeTiming },
    {
      label: latestNative ? `Native ae-shell (${latestNative.runLabel})` : "Native ae-shell",
      t: nativeTiming,
    },
  ]
    .filter((row) => row.t.count > 0)
    .map(
      (row) => `
      <tr>
        <td><b>${escapeHtml(row.label)}</b></td>
        <td class="num">${row.t.count}</td>
        <td class="num">${formatMs(row.t.minMs)}</td>
        <td class="num">${formatMs(row.t.p50Ms)}</td>
        <td class="num">${formatMs(row.t.p90Ms)}</td>
        <td class="num">${formatMs(row.t.maxMs)}</td>
        <td class="num">${formatMs(row.t.meanMs)}</td>
      </tr>`,
    )
    .join("\n");

  const slowestRows = compactSites
    .filter((s) => s.auxElapsedMs > 0)
    .toSorted((a, b) => b.auxElapsedMs - a.auxElapsedMs)
    .slice(0, 10)
    .map(
      (s) => `
      <tr>
        <td><b>${escapeHtml(s.id)}</b>${s.priority ? ' <span class="prio-tag">PRIORITY</span>' : ""}</td>
        <td class="num">${formatMs(s.auxElapsedMs)}</td>
        <td class="num">${formatMs(s.chromeElapsedMs)}</td>
        <td class="num">${s.visualFidelityDesktop.toFixed(1)}</td>
        <td>${s.timedOut ? '<span class="badge badge-fail">timeout</span>' : escapeHtml(s.auxFailureCategory)}</td>
      </tr>`,
    )
    .join("\n");

  const perfHtml = perfSnap
    ? `
  <h3>Quiet-Host Perf &amp; RSS (${escapeHtml(perfSnap.file)} · SHA <code>${escapeHtml(perfSnap.engineSha)}</code>)</h3>
  <table>
    <thead>
      <tr>
        <th>Target</th>
        <th class="num">Aux Warm Median</th>
        <th class="num">Chrome Warm Median</th>
        <th class="num">Aux Peak RSS</th>
        <th class="num">Chrome Tree RSS</th>
        <th class="num">Aux / Chrome RSS</th>
      </tr>
    </thead>
    <tbody>
      ${perfSnap.targets
        .map(
          (t) => `
      <tr>
        <td><b>${escapeHtml(t.target)}</b></td>
        <td class="num">${formatMs(t.auxWarmMedianMs)}</td>
        <td class="num">${formatMs(t.chromeWarmMedianMs)}</td>
        <td class="num">${t.auxPeakRssMb.toFixed(1)} MB</td>
        <td class="num">${t.chromeProcessTreeRssMb.toFixed(1)} MB</td>
        <td class="num">${t.auxVsChromeTreeRssPct.toFixed(1)}%</td>
      </tr>`,
        )
        .join("\n")}
    </tbody>
  </table>
  <div class="subtitle" style="margin-top:8px">
    500-op stress: serve <b>${perfSnap.stressServeSucceeded}/${perfSnap.stressServeTotal}</b> (${perfSnap.stressServeOpsPerSec} ops/s) ·
    nav <b>${perfSnap.stressNavSucceeded}/${perfSnap.stressNavTotal}</b> · crashes <b>${perfSnap.stressCrashes}</b>
  </div>`
    : "";

  if (!timingRows && !perfHtml) return "";

  return `
  <h2>Timings &amp; Perf / RSS Summary</h2>
  ${
    timingRows
      ? `<table>
    <thead>
      <tr>
        <th>Runner</th>
        <th class="num">Samples</th>
        <th class="num">Min</th>
        <th class="num">p50</th>
        <th class="num">p90</th>
        <th class="num">Max</th>
        <th class="num">Mean</th>
      </tr>
    </thead>
    <tbody>${timingRows}</tbody>
  </table>`
      : ""
  }
  ${
    slowestRows
      ? `<h3>Top 10 Slowest Aux Headless Desktop Renders</h3>
  <table>
    <thead>
      <tr>
        <th>Site</th>
        <th class="num">Aux Time</th>
        <th class="num">Chrome Time</th>
        <th class="num">Desktop Fidelity</th>
        <th>Outcome</th>
      </tr>
    </thead>
    <tbody>${slowestRows}</tbody>
  </table>`
      : ""
  }
  ${perfHtml}`;
}

function buildDefaultReproCommands(
  runLabel: string,
  latestWaveFile: string,
): ReproCommandEntry[] {
  return [
    {
      label: "Verify Compat Lint & Scoring Integrity Tests",
      command: "pnpm lint && node --test tools/compat/compat-scoring.test.ts",
    },
    {
      label: "Run Full 100-Site Headless Compat Lab (Dual-Series + Dashboard)",
      command: `node tools/compat/live-lab.ts --label ${runLabel} --out-dir /tmp/aux-compat-${runLabel} --save-evidence evidence/compat-lab/${runLabel}.json --timeout-ms 45000 --concurrency 3`,
    },
    {
      label: "Run Quiet-Host Perf & RSS Lab (Aux vs Chrome)",
      command: `node tools/compat/perf-rss-lab.ts --out evidence/compat-lab/perf-rss-${runLabel}.json`,
    },
    {
      label: "Run 5-Fixture Deterministic Interaction Lab",
      command: `node tools/compat/interaction-lab.ts --out evidence/compat-lab/interaction-fixtures-${runLabel}.json`,
    },
    {
      label: "Run Native macOS Window Pinned Journeys (Full 100-Site --all with Headless Overlap)",
      command: `node tools/compat/native-journey-lab.ts --all --label native-${runLabel} --headless-report evidence/compat-lab/${latestWaveFile || "wave8-100-2026-12-15.json"} --save-evidence evidence/compat-lab/native-journeys-${runLabel}.json`,
    },
    {
      label: "Run Native 6-Site Smoke Suite (ae-shell)",
      command: `python3 packaging/macos/native-journeys.py --binary target/release/ae-shell --shot-dir /tmp/aux-native-smoke --json-out evidence/compat-lab/native-journeys-smoke-${runLabel}.json`,
    },
    {
      label: "Single-Site Headless Repro (withaux.com Desktop)",
      command:
        "target/release/ae-shell-headless --url https://withaux.com --width 1280 --height 800 --out /tmp/withaux.png --telemetry-out /tmp/withaux-telemetry.json",
    },
  ];
}

function renderProvenanceAndReproSection(
  runLabel: string,
  engineSha: string,
  chromeVersion: string,
  reportPath: string,
  trends: TrendPoint[],
  nativeReports: NativeJourneyReport[],
  perfSnap: PerfRssSnapshot | null,
  reproCommands: ReproCommandEntry[],
): string {
  const provenanceRows: string[] = [];
  provenanceRows.push(`
      <tr>
        <td><b>Active Dashboard Run</b></td>
        <td><code>${escapeHtml(runLabel)}</code></td>
        <td><code>${escapeHtml(engineSha || "unlabeled")}</code></td>
        <td><code>${escapeHtml(chromeVersion || "n/a")}</code></td>
        <td><code>${escapeHtml(reportPath || "live-session")}</code></td>
      </tr>`);
  for (const t of trends) {
    provenanceRows.push(`
      <tr>
        <td>Headless 100-Site Snapshot</td>
        <td><code>${escapeHtml(t.label)}</code></td>
        <td><code>${escapeHtml(t.engineSha || "unlabeled")}</code></td>
        <td><code>${escapeHtml(t.chromeVersion || "n/a")}</code></td>
        <td><code>evidence/compat-lab/${escapeHtml(t.reportFile)}</code></td>
      </tr>`);
  }
  for (const n of nativeReports) {
    provenanceRows.push(`
      <tr>
        <td>Native Window Report</td>
        <td><code>${escapeHtml(n.runLabel)}</code></td>
        <td><code>${escapeHtml(n.engineSha || "unlabeled")}</code></td>
        <td><code>${escapeHtml(n.chromeVersion || "n/a")}</code></td>
        <td><code>${escapeHtml(n.shellTarget)}</code></td>
      </tr>`);
  }
  if (perfSnap) {
    provenanceRows.push(`
      <tr>
        <td>Perf &amp; RSS Report</td>
        <td><code>${escapeHtml(perfSnap.file.replace(/\.json$/, ""))}</code></td>
        <td><code>${escapeHtml(perfSnap.engineSha || "unlabeled")}</code></td>
        <td><code>${escapeHtml(perfSnap.chromeVersion || "n/a")}</code></td>
        <td><code>evidence/compat-lab/${escapeHtml(perfSnap.file)}</code></td>
      </tr>`);
  }

  const reproRows = reproCommands
    .map(
      (entry) => `
      <div class="repro-item">
        <div class="repro-head">
          <b>${escapeHtml(entry.label)}</b>
          ${renderCopyButton(entry.command)}
        </div>
        <pre class="repro-code"><code>${escapeHtml(entry.command)}</code></pre>
      </div>`,
    )
    .join("\n");

  return `
  <h2>Engine &amp; Report Provenance (Exact SHAs)</h2>
  <table>
    <thead>
      <tr>
        <th>Artifact Kind</th>
        <th>Run / Snapshot</th>
        <th>Exact Engine SHA</th>
        <th>Chrome Version</th>
        <th>Artifact / Target</th>
      </tr>
    </thead>
    <tbody>${provenanceRows.join("\n")}</tbody>
  </table>

  <h2>Copyable Reproduction Commands</h2>
  <div class="repro-grid">${reproRows}</div>`;
}

function statusBadge(status: SiteEvaluation["overallStatus"]): string {
  if (status === "recognizably-correct") {
    return '<span class="badge badge-pass">Recognizably Correct</span>';
  }
  if (status === "meaningful-degraded") {
    return '<span class="badge badge-warn">Meaningful (Degraded)</span>';
  }
  if (status === "non-meaningful-png") {
    return '<span class="badge badge-bad">Blank / Non-Meaningful PNG</span>';
  }
  if (status === "challenge-blocked") {
    return '<span class="badge badge-gate">Bot / Auth Gate</span>';
  }
  return '<span class="badge badge-fail">Failed</span>';
}

function renderViewportCard(
  outDir: string,
  label: string,
  vp: ViewportEvaluation,
): string {
  const chromeRel = relMedia(outDir, vp.chrome.screenshotPath);
  const auxRel = relMedia(outDir, vp.aux.screenshotPath);
  const heatRel = relMedia(outDir, vp.heatmapPath);
  const ssimText = vp.comparison ? vp.comparison.ssim.toFixed(3) : "n/a";
  const edgeText = vp.comparison ? vp.comparison.edgeSimilarity.toFixed(3) : "n/a";
  const quadText = vp.comparison
    ? `${vp.comparison.actualStats.occupiedQuadrants}/${vp.comparison.referenceStats.occupiedQuadrants}`
    : "n/a";
  const tel = vp.aux.telemetry;

  return `
    <div class="vp-panel">
      <div class="vp-head">
        <strong>${escapeHtml(label)} (${vp.viewport.width}x${vp.viewport.height})</strong>
        <span>Fidelity: <b>${vp.visualFidelityScore.toFixed(1)}</b>/100 · SSIM: ${ssimText} · Edge: ${edgeText} · Quadrants: ${quadText}</span>
      </div>
      <div class="img-grid">
        <div class="img-box">
          <div class="img-label">Chrome for Testing (${vp.chrome.httpStatus || "err"}, ${vp.chrome.elapsedMs}ms)</div>
          ${chromeRel ? `<img loading="lazy" src="${escapeHtml(chromeRel)}" alt="Chrome">` : `<div class="img-missing">No Chrome screenshot (${escapeHtml(vp.chrome.error || "failed")})</div>`}
        </div>
        <div class="img-box">
          <div class="img-label">Aux Engine (${vp.aux.ok ? `${vp.aux.elapsedMs}ms` : escapeHtml(vp.aux.failureCategory)})</div>
          ${auxRel ? `<img loading="lazy" src="${escapeHtml(auxRel)}" alt="Aux">` : `<div class="img-missing">${escapeHtml(vp.aux.failureSignature || "No PNG produced")}</div>`}
        </div>
        <div class="img-box">
          <div class="img-label">Pixel Diff Heatmap</div>
          ${heatRel ? `<img loading="lazy" src="${escapeHtml(heatRel)}" alt="Heatmap">` : `<div class="img-missing">No heatmap</div>`}
        </div>
      </div>
      <div class="vp-meta">
        <span><b>Meaningful:</b> ${vp.meaningfulRender ? "YES" : `NO (${escapeHtml(vp.meaningfulRejectReason)})`}</span>
        <span><b>Interactive:</b> ${escapeHtml(vp.interactiveUsability)} (Chrome: ${vp.chrome.interactiveLinksCount} links, ${vp.chrome.interactiveControlsCount} controls, scroll=${vp.chrome.chromeScrollWorked ? "ok" : vp.chrome.chromeScrollTested ? "fail" : "n/a"}, focus=${vp.chrome.chromeFocusWorked ? "ok" : vp.chrome.chromeFocusTested ? "fail" : "n/a"})</span>
        <span><b>Chrome words:</b> ${vp.chrome.wordCount} · <b>Chrome JS err:</b> ${vp.chrome.jsExceptions.length} · <b>Chrome failed res:</b> ${vp.chrome.failedResources.length}</span>
        ${tel ? `<span><b>Aux:</b> sheets=${tel.stylesheets} (inert=${tel.inertStylesheets}), scripts=${tel.scriptsExecuted} (err=${tel.scriptErrors}), glyphRuns=${tel.glyphRuns}, displayItems=${tel.displayItems}, resFail=${tel.resourceFailures}, svgSkip=${tel.unsupportedSvgElements}, droppedOOF=${tel.droppedOutOfFlow}${tel.interactionProbe ? `, probe(scroll=${tel.interactionProbe.scrollAfterY}, focus=${tel.interactionProbe.focusedCount}/${tel.interactionProbe.focusableCount}, click=${tel.interactionProbe.clickedCount}/${tel.interactionProbe.clickableCount}, links=${tel.interactionProbe.validLinkHrefs}/${tel.interactionProbe.linkCount}, forms=${tel.interactionProbe.formControlsUpdated}/${tel.interactionProbe.formControlsProbed}, postErr=${tel.interactionProbe.postInteractionErrors})` : ""}</span>` : ""}
      </div>
      ${tel && (tel.scriptErrorMessages.length > 0 || tel.resourceErrorMessages.length > 0) ? `<div class="err-list">${tel.scriptErrorMessages.slice(0, 3).map((m) => `<div><b>JS err:</b> <code>${escapeHtml(m)}</code></div>`).join("")}${tel.resourceErrorMessages.slice(0, 3).map((m) => `<div><b>Res err:</b> <code>${escapeHtml(m)}</code></div>`).join("")}</div>` : ""}
      <div class="repro"><code>${escapeHtml(vp.aux.reproCommand)}</code> ${renderCopyButton(vp.aux.reproCommand)}</div>
    </div>
  `;
}

export function generateDashboardHtml(
  outDir: string,
  evidenceDir: string,
  runLabel: string,
  generatedAt: string,
  chromeVersion: string,
  metrics: CorpusSummaryMetrics,
  clusters: RootCauseCluster[],
  results: SiteEvaluation[],
  baseline: BaselineComparison | null = null,
  nativeReportsOverride: NativeJourneyReport[] | null = null,
  taskBasedMetricsOverride: TaskBasedSummaryMetrics | null = null,
  options: DashboardRenderOptions = {},
): string {
  const trends = loadHistoryTrends(evidenceDir);
  const orderedWaves = trends
    .filter((t) => isOrderedWave100(t))
    .toSorted((a, b) => waveSortOrder(a.label) - waveSortOrder(b.label));
  const latestWave = orderedWaves.length > 0 ? orderedWaves[orderedWaves.length - 1] : null;
  const prevWave = orderedWaves.length >= 2 ? orderedWaves[orderedWaves.length - 2] : null;
  const transitions = buildWaveTransitions(trends);
  const latestTransition = transitions.length > 0 ? transitions[transitions.length - 1] : null;
  const regressions = prevWave && latestWave ? computeWaveRegressions(prevWave, latestWave) : [];

  const taskMetrics = taskBasedMetricsOverride ?? buildDualSeriesFromLive(results).taskBasedMetrics;
  const nativeReports = nativeReportsOverride ?? loadNativeJourneyReportsFromDir(evidenceDir);
  const perfSnap = loadLatestPerfRssSnapshot(evidenceDir);

  const activeEngineSha = options.engineSha || latestWave?.engineSha || "";
  const activeCompactSites =
    results.length > 0
      ? siteEvaluationsToCompact(results)
      : latestWave
        ? [...latestWave.sitesById.values()]
        : [];
  const failureCategories = summarizeFailureCategories(activeCompactSites);
  const reproCommands =
    options.reproCommands && options.reproCommands.length > 0
      ? options.reproCommands
      : buildDefaultReproCommands(runLabel, latestWave?.reportFile ?? "");

  const clusterRows = clusters
    .map(
      (c) => `
      <tr>
        <td><code>${escapeHtml(c.bucket)}</code></td>
        <td><span class="owner-pill owner-${escapeHtml(c.ownerHint)}">${escapeHtml(c.ownerHint)}</span></td>
        <td class="num"><b>${c.count}</b></td>
        <td class="num"><b>${c.priorityCount}</b></td>
        <td>${escapeHtml(c.sampleSites.join(", "))}</td>
        <td><div class="err-list">${c.sampleErrors.map((e) => `<div>${escapeHtml(e)}</div>`).join("")}</div></td>
        <td><code>${escapeHtml(c.sampleReproCommand)}</code> ${renderCopyButton(c.sampleReproCommand)}</td>
      </tr>
    `,
    )
    .join("\n");

  const trendRows = trends
    .map((t, idx) => {
      const prev = idx > 0 ? trends[idx - 1] : null;
      const deltaCell =
        prev && prev.totalSites === t.totalSites
          ? `${formatSignedDelta(t.recognizableDesktop - prev.recognizableDesktop)} rec · ${formatSignedDelta(t.strongFidelityDesktop - prev.strongFidelityDesktop)} strong · ${formatSignedDelta(t.meanFidelityDesktop - prev.meanFidelityDesktop, 1)} fid`
          : "baseline";
      return `
      <tr>
        <td><b>${escapeHtml(t.label)}</b></td>
        <td><code>${escapeHtml(t.engineSha || "n/a")}</code><br><span class="muted">${escapeHtml(t.timestamp)}</span></td>
        <td class="num">${t.meaningfulDesktop} / ${t.totalSites}</td>
        <td class="num"><b>${t.recognizableDesktop} / ${t.totalSites}</b></td>
        <td class="num">${t.strongFidelityDesktop} / ${t.totalSites}</td>
        <td class="num">${t.meanFidelityDesktop.toFixed(1)}</td>
        <td class="num">${t.v2FunctionalProbeDesktop} / ${t.totalSites}</td>
        <td class="num">${t.legacyReadyDesktop} / ${t.totalSites}</td>
        <td class="num">${t.reachableSites} / ${t.totalSites}</td>
        <td class="num">${t.timeouts} / ${t.crashes}</td>
        <td>${escapeHtml(deltaCell)}</td>
      </tr>
    `;
    })
    .join("\n");

  const transitionRows = transitions
    .map(
      (tr) => `
      <tr>
        <td><b>${escapeHtml(tr.fromLabel)}</b> → <b>${escapeHtml(tr.toLabel)}</b></td>
        <td class="num">${tr.intersectionReachable}</td>
        <td class="num">${tr.recFromOnIntersection} → ${tr.recToOnIntersection} (${formatSignedDelta(tr.recToOnIntersection - tr.recFromOnIntersection)})</td>
        <td class="num">+${tr.recGained} / -${tr.recLost}</td>
        <td class="num">${tr.readyFromOnIntersection} → ${tr.readyToOnIntersection} (${formatSignedDelta(tr.readyToOnIntersection - tr.readyFromOnIntersection)})</td>
        <td class="num">+${tr.readyGained} / -${tr.readyLost}</td>
      </tr>
    `,
    )
    .join("\n");

  const dualSeriesRows = [
    renderDualSeriesRow("All Pinned Sites (All-Site Denominator)", taskMetrics.allSites),
    renderDualSeriesRow("Matched Reachable (Separate Denominator)", taskMetrics.matchedReachable),
    renderDualSeriesRow("Priority 20 Subset", taskMetrics.priority),
  ].join("\n");

  const nativeSectionHtml = renderNativeSection(
    nativeReports,
    results,
    latestWave?.sitesById ?? new Map(),
  );
  const screenshotPairsHtml = renderScreenshotPairsSection(
    outDir,
    options.screenshotPairs ?? [],
    results,
  );
  const regressionsHtml = renderRegressionsSection(regressions, latestTransition);
  const failureCategoryHtml = renderFailureCategorySection(
    failureCategories,
    activeCompactSites.length,
  );
  const timingsAndPerfHtml = renderTimingsAndPerfSection(
    activeCompactSites,
    nativeReports,
    perfSnap,
  );
  const provenanceAndReproHtml = renderProvenanceAndReproSection(
    runLabel,
    activeEngineSha,
    chromeVersion,
    options.reportPath ?? "",
    trends,
    nativeReports,
    perfSnap,
    reproCommands,
  );

  let improvedCount = 0;
  let regressedCount = 0;
  const siteCards = results
    .map((r) => {
      const prev = baseline?.sitesById.get(r.site.id) ?? null;
      const deltaFidelity = prev ? r.combinedVisualFidelity - prev.combinedVisualFidelity : 0;
      const statusDelta = prev ? statusRank(r.overallStatus) - statusRank(prev.overallStatus) : 0;
      let transition = "unchanged";
      let transitionBadge = "";
      if (prev) {
        if (statusDelta > 0 || (statusDelta === 0 && deltaFidelity >= 5)) {
          transition = "improved";
          improvedCount++;
          transitionBadge = `<span class="badge badge-pass">Improved (${formatSignedDelta(deltaFidelity, 1)})</span>`;
        } else if (statusDelta < 0 || (statusDelta === 0 && deltaFidelity <= -5)) {
          transition = "regressed";
          regressedCount++;
          transitionBadge = `<span class="badge badge-fail">Regressed (${formatSignedDelta(deltaFidelity, 1)})</span>`;
        } else {
          transitionBadge = `<span class="cat-tag">Δ ${formatSignedDelta(deltaFidelity, 1)}</span>`;
        }
      }
      return `
      <details class="site-card" data-priority="${r.site.priority ? "1" : "0"}" data-status="${escapeHtml(r.overallStatus)}" data-category="${escapeHtml(r.site.category)}" data-transition="${transition}" ${r.site.rank <= 5 ? "open" : ""}>
        <summary>
          <span class="rank">#${r.site.rank}</span>
          ${r.site.priority ? '<span class="prio-tag">PRIORITY</span>' : ""}
          <span class="site-url">${escapeHtml(r.site.url)}</span>
          <span class="cat-tag">${escapeHtml(r.site.category)}</span>
          ${statusBadge(r.overallStatus)}
          <span class="fidelity-pill">Fidelity ${r.combinedVisualFidelity.toFixed(1)}</span>
          ${transitionBadge}
          <span class="root-pill">${escapeHtml(r.primaryRootCauseBucket)}</span>
        </summary>
        <div class="site-body">
          <div class="site-summary-line">
            <b>Final URL:</b> ${escapeHtml(r.desktop.chrome.finalUrl)} ·
            <b>Title:</b> ${escapeHtml(r.desktop.chrome.title || "(empty)")} ·
            <b>Root cause:</b> ${escapeHtml(r.primaryRootCauseDetail)}
          </div>
          ${renderViewportCard(outDir, "Desktop", r.desktop)}
          ${renderViewportCard(outDir, "Narrow", r.narrow)}
        </div>
      </details>
    `;
    })
    .join("\n");

  const html = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Aux Engine Compatibility Lab — ${escapeHtml(runLabel)}</title>
<style>
  :root {
    --bg: #0b0d10;
    --panel: #13171d;
    --border: #252c37;
    --text: #e6ebf2;
    --muted: #8e9aab;
    --accent: #5fa8ff;
    --good: #2ec27e;
    --warn: #f5c211;
    --bad: #ff7b47;
    --fail: #e04f5f;
    --gate: #a371f7;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0; padding: 24px; background: var(--bg); color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    font-size: 13px; line-height: 1.45;
  }
  h1, h2, h3 { margin: 0 0 12px; font-weight: 600; }
  h1 { font-size: 22px; }
  h2 { font-size: 16px; margin-top: 28px; color: #cfd8e3; }
  h3 { font-size: 14px; margin-top: 18px; color: #b7c4d6; }
  .subtitle { color: var(--muted); margin-bottom: 16px; }
  .muted { color: var(--muted); font-size: 11px; }
  .kpi-grid {
    display: grid; grid-template-columns: repeat(auto-fit, minmax(175px, 1fr));
    gap: 10px; margin-bottom: 20px;
  }
  .kpi {
    background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 12px;
  }
  .kpi-label { color: var(--muted); font-size: 11px; text-transform: uppercase; letter-spacing: 0.04em; }
  .kpi-val { font-size: 22px; font-weight: 700; margin-top: 4px; }
  .kpi-sub { color: var(--muted); font-size: 11px; margin-top: 2px; }
  table {
    width: 100%; border-collapse: collapse; background: var(--panel);
    border: 1px solid var(--border); border-radius: 8px; overflow: hidden;
  }
  th, td {
    text-align: left; padding: 8px 10px; border-bottom: 1px solid var(--border);
    vertical-align: top;
  }
  th { background: #181d25; color: var(--muted); font-size: 11px; text-transform: uppercase; }
  td.num { text-align: right; font-variant-numeric: tabular-nums; }
  code {
    background: #1b212b; padding: 2px 5px; border-radius: 4px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px;
    word-break: break-all;
  }
  .badge, .prio-tag, .cat-tag, .fidelity-pill, .root-pill, .owner-pill {
    display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 11px; font-weight: 600;
  }
  .badge-pass { background: rgba(46, 194, 126, 0.16); color: var(--good); }
  .badge-warn { background: rgba(245, 194, 17, 0.16); color: var(--warn); }
  .badge-bad { background: rgba(255, 123, 71, 0.16); color: var(--bad); }
  .badge-fail { background: rgba(224, 79, 95, 0.16); color: var(--fail); }
  .badge-gate { background: rgba(163, 113, 247, 0.16); color: var(--gate); }
  .prio-tag { background: rgba(95, 168, 255, 0.18); color: var(--accent); }
  .cat-tag, .root-pill { background: #1c222c; color: var(--muted); }
  .fidelity-pill { background: #192431; color: #b9d7ff; font-variant-numeric: tabular-nums; }
  .owner-render-eng { background: rgba(95, 168, 255, 0.18); color: var(--accent); }
  .owner-runtime-net { background: rgba(255, 123, 71, 0.18); color: var(--bad); }
  .owner-external-gate { background: rgba(163, 113, 247, 0.18); color: var(--gate); }
  .owner-shell-ui { background: rgba(46, 194, 126, 0.18); color: var(--good); }
  .filters { display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0; }
  .filters button, .copy-btn {
    background: var(--panel); color: var(--text); border: 1px solid var(--border);
    padding: 5px 10px; border-radius: 6px; cursor: pointer; font-size: 11px;
  }
  .filters button.active, .copy-btn:hover { border-color: var(--accent); color: var(--accent); }
  .pair-list { display: grid; grid-template-columns: repeat(auto-fit, minmax(460px, 1fr)); gap: 12px; }
  .pair-card {
    background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 12px;
  }
  .pair-grid { display: grid; grid-template-columns: repeat(2, 1fr); gap: 8px; }
  .repro-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(420px, 1fr)); gap: 10px; }
  .repro-item {
    background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 10px;
  }
  .repro-head { display: flex; justify-content: space-between; align-items: center; gap: 8px; margin-bottom: 6px; }
  .repro-code { margin: 0; white-space: pre-wrap; word-break: break-all; }
  .site-card {
    background: var(--panel); border: 1px solid var(--border); border-radius: 8px;
    margin-bottom: 10px;
  }
  .site-card summary {
    cursor: pointer; padding: 10px 12px; display: flex; flex-wrap: wrap;
    align-items: center; gap: 8px; list-style: none;
  }
  .rank { color: var(--muted); font-variant-numeric: tabular-nums; min-width: 30px; }
  .site-url { font-weight: 600; color: var(--text); }
  .site-body { padding: 0 12px 12px; border-top: 1px solid var(--border); }
  .site-summary-line { padding: 8px 0; color: #cbd4e0; }
  .vp-panel { background: #0e1217; border: 1px solid var(--border); border-radius: 6px; padding: 10px; margin-top: 8px; }
  .vp-head { display: flex; justify-content: space-between; flex-wrap: wrap; gap: 8px; margin-bottom: 8px; }
  .img-grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 8px; }
  .img-box { background: #07090b; border: 1px solid var(--border); border-radius: 4px; padding: 6px; }
  .img-label { font-size: 11px; color: var(--muted); margin-bottom: 4px; }
  .img-box img { width: 100%; height: auto; display: block; border-radius: 2px; background: #fff; }
  .img-missing { padding: 28px 10px; text-align: center; color: var(--fail); font-size: 11px; }
  .vp-meta { display: flex; flex-wrap: wrap; gap: 12px; margin-top: 8px; font-size: 11px; color: var(--muted); }
  .repro { margin-top: 6px; display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .err-list div { margin-bottom: 3px; font-size: 11px; color: #cbd4e0; }
</style>
</head>
<body>
  <h1>Aux Engine Real-World Compatibility Lab</h1>
  <div class="subtitle">
    Run: <b>${escapeHtml(runLabel)}</b> ·
    Engine SHA: <code>${escapeHtml(activeEngineSha || "unlabeled")}</code> ·
    Generated: ${escapeHtml(generatedAt)} ·
    Oracle: Chrome for Testing <code>${escapeHtml(chromeVersion)}</code> ·
    Denominator: all <b>${metrics.totalSites}</b> pinned sites (${metrics.prioritySites} priority)
  </div>

  <div class="kpi-grid">
    <div class="kpi">
      <div class="kpi-label">Meaningful Renders (Desktop)</div>
      <div class="kpi-val">${metrics.meaningfulRendersDesktop} / ${metrics.totalSites}</div>
      <div class="kpi-sub">${pct(metrics.meaningfulRendersDesktop, metrics.totalSites)} · Both viewports: ${metrics.meaningfulRendersBoth}/${metrics.totalSites}</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Recognizably Correct (Desktop)</div>
      <div class="kpi-val">${metrics.recognizablyCorrectDesktop} / ${metrics.totalSites}</div>
      <div class="kpi-sub">${pct(metrics.recognizablyCorrectDesktop, metrics.totalSites)} · Both viewports: ${metrics.recognizablyCorrectBoth}/${metrics.totalSites}</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Priority 20 Meaningful / Correct</div>
      <div class="kpi-val">${metrics.priorityMeaningfulDesktop} / ${metrics.priorityRecognizableDesktop}</div>
      <div class="kpi-sub">Out of ${metrics.prioritySites} priority sites · Strong (&ge;80): ${taskMetrics.priority.strongFidelityDesktop}</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Mean Visual Fidelity</div>
      <div class="kpi-val">${metrics.meanVisualFidelityDesktop.toFixed(1)}</div>
      <div class="kpi-sub">Desktop (Narrow: ${metrics.meanVisualFidelityNarrow.toFixed(1)} · Reachable: ${taskMetrics.matchedReachable.meanFidelityDesktop.toFixed(1)})</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Aux PNGs Produced</div>
      <div class="kpi-val">${metrics.auxPngProducedDesktop} / ${metrics.totalSites}</div>
      <div class="kpi-sub">Narrow: ${metrics.auxPngProducedNarrow}/${metrics.totalSites}</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Network / Bot Gates</div>
      <div class="kpi-val">${metrics.chromeNetworkAvailable} / ${metrics.challengeOrAuthWalls}</div>
      <div class="kpi-sub">Reachable / Bot-or-Auth gated</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Crashes / Timeouts</div>
      <div class="kpi-val">${metrics.crashes} / ${metrics.timeouts}</div>
      <div class="kpi-sub">Process crashes / hard timeouts</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Headlessly Interactive</div>
      <div class="kpi-val">${metrics.interactionReadyDesktop} / ${metrics.totalSites}</div>
      <div class="kpi-sub">Strict zero-error · v2 Functional Probe: ${taskMetrics.allSites.interactionFunctionalDesktop}/${metrics.totalSites}</div>
    </div>
    ${
      baseline
        ? `<div class="kpi">
      <div class="kpi-label">Delta vs ${escapeHtml(baseline.label)}</div>
      <div class="kpi-val">${formatSignedDelta(metrics.meaningfulRendersDesktop - baseline.meaningfulDesktop)} / ${formatSignedDelta(metrics.recognizablyCorrectDesktop - baseline.recognizableDesktop)}</div>
      <div class="kpi-sub">Meaningful / Correct · Fidelity ${formatSignedDelta(metrics.meanVisualFidelityDesktop - baseline.meanFidelityDesktop, 1)} · Improved ${improvedCount}, Regressed ${regressedCount}</div>
    </div>`
        : ""
    }
  </div>

  <h2>Dual-Series Scoring (${LEGACY_SCORING_VERSION} + ${TASK_SCORING_VERSION} on Identical Inputs)</h2>
  <table>
    <thead>
      <tr>
        <th>Denominator Slice</th>
        <th class="num">N</th>
        <th class="num">Meaningful (Desktop)</th>
        <th class="num">Recognizable (Desktop)</th>
        <th class="num">Strong (&ge;80)</th>
        <th class="num">Mean Fidelity</th>
        <th class="num">v2 Functional Probe</th>
        <th class="num">v1 Strict Ready</th>
        <th class="num">Zero Script Err</th>
      </tr>
    </thead>
    <tbody>${dualSeriesRows}</tbody>
  </table>
  <div class="subtitle" style="margin-top:8px">
    v2 Outcomes: task-verified=<b>${taskMetrics.outcomes.taskVerified}</b> · interactive-clean=<b>${taskMetrics.outcomes.interactiveClean}</b> ·
    interactive-with-load-errors=<b>${taskMetrics.outcomes.interactiveWithLoadErrors}</b> · visual-only=<b>${taskMetrics.outcomes.visualOnly}</b> ·
    degraded=<b>${taskMetrics.outcomes.degraded}</b> · blocked-external=<b>${taskMetrics.outcomes.blockedExternal}</b> · failed=<b>${taskMetrics.outcomes.failed}</b>
  </div>

  ${
    trends.length > 0
      ? `<h2>Full Multi-Wave Progression (baseline-100-clean → Latest)</h2>
      <table>
        <thead>
          <tr>
            <th>Wave Snapshot</th>
            <th>Exact Engine SHA / Timestamp</th>
            <th class="num">Meaningful</th>
            <th class="num">Recognizable</th>
            <th class="num">Strong (&ge;80)</th>
            <th class="num">Mean Fid</th>
            <th class="num">v2 Func Probe</th>
            <th class="num">v1 Strict Ready</th>
            <th class="num">Reachable</th>
            <th class="num">TO / Crash</th>
            <th>Delta vs Prev</th>
          </tr>
        </thead>
        <tbody>${trendRows}</tbody>
      </table>`
      : ""
  }

  ${
    transitions.length > 0
      ? `<h2>Wave-to-Wave Transition Matrix (Matched-Reachable Intersection &amp; All-100 Deltas)</h2>
      <table>
        <thead>
          <tr>
            <th>Transition</th>
            <th class="num">Matched Reachable ∩</th>
            <th class="num">Recognizable (on ∩)</th>
            <th class="num">Recognizable All-100 (+/-)</th>
            <th class="num">v1 Ready (on ∩)</th>
            <th class="num">v1 Ready All-100 (+/-)</th>
          </tr>
        </thead>
        <tbody>${transitionRows}</tbody>
      </table>`
      : ""
  }

  ${regressionsHtml}

  ${screenshotPairsHtml}

  ${nativeSectionHtml}

  ${failureCategoryHtml}

  ${timingsAndPerfHtml}

  <h2>Ranked Root-Cause Failure Clusters</h2>
  <table>
    <thead>
      <tr>
        <th>Root Cause Bucket</th>
        <th>Owner</th>
        <th class="num">Sites</th>
        <th class="num">Priority</th>
        <th>Sample Sites</th>
        <th>Observed Diagnostics</th>
        <th>Repro Command</th>
      </tr>
    </thead>
    <tbody>
      ${clusterRows || '<tr><td colspan="7">No failure clusters recorded.</td></tr>'}
    </tbody>
  </table>

  ${provenanceAndReproHtml}

  <h2>Per-Site Side-by-Side Comparison (${results.length} Sites)</h2>
  <div class="filters">
    <button class="active" onclick="filterSites('all', this)">All (${results.length})</button>
    <button onclick="filterSites('priority', this)">Priority (${metrics.prioritySites})</button>
    <button onclick="filterSites('meaningful', this)">Meaningful (${metrics.meaningfulRendersDesktop})</button>
    <button onclick="filterSites('failed', this)">Non-Meaningful / Failed</button>
    <button onclick="filterSites('gate', this)">Bot / Auth Gated</button>
    ${baseline ? `<button onclick="filterSites('improved', this)">Improved (${improvedCount})</button>` : ""}
    ${baseline ? `<button onclick="filterSites('regressed', this)">Regressed (${regressedCount})</button>` : ""}
  </div>
  <div id="site-list">
    ${siteCards}
  </div>

  <script>
    function filterSites(mode, btn) {
      for (const b of document.querySelectorAll('.filters button')) b.classList.remove('active');
      btn.classList.add('active');
      for (const card of document.querySelectorAll('.site-card')) {
        const prio = card.dataset.priority === '1';
        const status = card.dataset.status;
        const transition = card.dataset.transition;
        let show = true;
        if (mode === 'priority') show = prio;
        else if (mode === 'meaningful') show = status === 'recognizably-correct' || status === 'meaningful-degraded';
        else if (mode === 'failed') show = status === 'non-meaningful-png' || status === 'failed';
        else if (mode === 'gate') show = status === 'challenge-blocked';
        else if (mode === 'improved') show = transition === 'improved';
        else if (mode === 'regressed') show = transition === 'regressed';
        card.style.display = show ? 'block' : 'none';
      }
    }

    function copyCmd(btn) {
      const cmd = btn.dataset.cmd || '';
      const finish = () => {
        const prev = btn.textContent;
        btn.textContent = 'Copied!';
        setTimeout(() => { btn.textContent = prev; }, 1400);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(cmd).then(finish, finish);
      } else {
        const area = document.createElement('textarea');
        area.value = cmd;
        document.body.appendChild(area);
        area.select();
        document.execCommand('copy');
        document.body.removeChild(area);
        finish();
      }
    }
  </script>
</body>
</html>
`;
  const outPath = join(outDir, "dashboard.html");
  writeFileSync(outPath, html);
  return outPath;
}
