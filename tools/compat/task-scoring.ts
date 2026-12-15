// Versioned v2 task-based compatibility scoring series alongside verbatim v1 legacy scoring.
// Always preserves all corpus sites in the all-site denominator and reports matched-reachable separately.

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalBoolean,
  optionalNumber,
  optionalString,
  type JsonObject,
} from "./json-schema.ts";
import {
  summarizeCorpus,
  type CorpusSummaryMetrics,
  type SiteEvaluation,
} from "./scoring.ts";

export const LEGACY_SCORING_VERSION = "v1-legacy";
export const TASK_SCORING_VERSION = "v2-task-based";

export type JourneyTaskStatus = "passed" | "failed" | "blocked-external" | "not-run";

export type TaskSiteOutcome =
  | "task-verified"
  | "interactive-clean"
  | "interactive-with-load-errors"
  | "visual-only"
  | "degraded"
  | "blocked-external"
  | "failed";

export interface TaskOutcomeCounts {
  taskVerified: number;
  interactiveClean: number;
  interactiveWithLoadErrors: number;
  visualOnly: number;
  degraded: number;
  blockedExternal: number;
  failed: number;
}

export interface TaskSiteInput {
  rank: number;
  id: string;
  priority: boolean;
  category: string;
  networkAvailable: boolean;
  botChallengeOrAuthWall: boolean;
  auxOk: boolean;
  crashed: boolean;
  timedOut: boolean;
  meaningfulDesktop: boolean;
  recognizableDesktop: boolean;
  visualFidelityDesktop: number;
  legacyInteractiveUsability: string;
  chromeScrollWorked: boolean;
  chromeJsExceptions: number;
  scriptsExecuted: number;
  scriptErrors: number;
  resourceFailures: number;
  probePresent: boolean;
  probeScrollStartY: number;
  probeScrollAfterY: number;
  probeFocusableCount: number;
  probeFocusedCount: number;
  probeClickableCount: number;
  probeClickedCount: number;
  probeValidLinkHrefs: number;
  probeFormControlsProbed: number;
  probeFormControlsUpdated: number;
  probePostInteractionErrors: number;
}

export interface TaskSiteEvaluation {
  rank: number;
  id: string;
  priority: boolean;
  category: string;
  networkAvailable: boolean;
  botChallengeOrAuthWall: boolean;
  meaningfulDesktop: boolean;
  recognizableDesktop: boolean;
  strongFidelityDesktop: boolean;
  visualFidelityDesktop: number;
  runtimeZeroErrors: boolean;
  interactionFunctionalDesktop: boolean;
  interactionStrictZeroErrorsDesktop: boolean;
  journeyStatus: JourneyTaskStatus;
  outcome: TaskSiteOutcome;
}

export interface DenominatorTaskMetrics {
  denominator: number;
  meaningfulDesktop: number;
  recognizableDesktop: number;
  strongFidelityDesktop: number;
  meanFidelityDesktop: number;
  runtimeZeroErrors: number;
  interactionFunctionalDesktop: number;
  interactionStrictZeroErrorsDesktop: number;
  journeyValidated: number;
  journeyPassed: number;
  journeyFailed: number;
  journeyBlockedExternal: number;
}

export interface TaskBasedSummaryMetrics {
  scoringVersion: typeof TASK_SCORING_VERSION;
  allSites: DenominatorTaskMetrics;
  matchedReachable: DenominatorTaskMetrics;
  priority: DenominatorTaskMetrics;
  outcomes: TaskOutcomeCounts;
}

export interface DualSeriesReport {
  legacyScoringVersion: typeof LEGACY_SCORING_VERSION;
  taskScoringVersion: typeof TASK_SCORING_VERSION;
  legacyMetrics: CorpusSummaryMetrics;
  taskBasedMetrics: TaskBasedSummaryMetrics;
  legacyRecomputedMatchesStored: boolean;
}

function round1(value: number): number {
  return Math.round(value * 10) / 10;
}

function mean1(nums: number[]): number {
  if (nums.length === 0) return 0;
  return round1(nums.reduce((sum, n) => sum + n, 0) / nums.length);
}

export function evaluateTaskSiteInput(
  input: TaskSiteInput,
  journeyStatus: JourneyTaskStatus = "not-run",
): TaskSiteEvaluation {
  const strongFidelityDesktop = input.recognizableDesktop && input.visualFidelityDesktop >= 80;
  const runtimeZeroErrors =
    input.auxOk &&
    !input.crashed &&
    !input.timedOut &&
    input.scriptErrors === 0 &&
    input.probePostInteractionErrors === 0;

  let interactionFunctionalDesktop = false;
  if (
    input.meaningfulDesktop &&
    input.auxOk &&
    !input.crashed &&
    !input.timedOut &&
    !input.botChallengeOrAuthWall
  ) {
    if (input.probePresent) {
      const scrollOk = !input.chromeScrollWorked || input.probeScrollAfterY > input.probeScrollStartY;
      const totalInteractive =
        input.probeFocusableCount + input.probeClickableCount + input.probeFormControlsProbed;
      const totalResponded =
        input.probeFocusedCount + input.probeClickedCount + input.probeFormControlsUpdated;
      const controlsOk =
        totalInteractive === 0 || totalResponded > 0 || input.probeValidLinkHrefs > 0;
      interactionFunctionalDesktop =
        scrollOk && controlsOk && input.probePostInteractionErrors === 0;
    } else {
      interactionFunctionalDesktop =
        input.resourceFailures === 0 &&
        (input.scriptsExecuted > 0 || input.chromeJsExceptions === 0);
    }
  }

  const interactionStrictZeroErrorsDesktop =
    input.legacyInteractiveUsability === "headlessly-ready";

  let outcome: TaskSiteOutcome = "failed";
  if (input.botChallengeOrAuthWall && !input.meaningfulDesktop) {
    outcome = "blocked-external";
  } else if (journeyStatus === "passed" && input.recognizableDesktop && runtimeZeroErrors) {
    outcome = "task-verified";
  } else if (interactionStrictZeroErrorsDesktop && input.recognizableDesktop) {
    outcome = "interactive-clean";
  } else if (interactionFunctionalDesktop && input.meaningfulDesktop && input.scriptErrors > 0) {
    outcome = "interactive-with-load-errors";
  } else if (input.recognizableDesktop) {
    outcome = "visual-only";
  } else if (input.meaningfulDesktop) {
    outcome = "degraded";
  }

  return {
    rank: input.rank,
    id: input.id,
    priority: input.priority,
    category: input.category,
    networkAvailable: input.networkAvailable,
    botChallengeOrAuthWall: input.botChallengeOrAuthWall,
    meaningfulDesktop: input.meaningfulDesktop,
    recognizableDesktop: input.recognizableDesktop,
    strongFidelityDesktop,
    visualFidelityDesktop: input.visualFidelityDesktop,
    runtimeZeroErrors,
    interactionFunctionalDesktop,
    interactionStrictZeroErrorsDesktop,
    journeyStatus,
    outcome,
  };
}

function summarizeSlice(rows: TaskSiteEvaluation[]): DenominatorTaskMetrics {
  const journeyValidated = rows.filter((r) => r.journeyStatus !== "not-run").length;
  return {
    denominator: rows.length,
    meaningfulDesktop: rows.filter((r) => r.meaningfulDesktop).length,
    recognizableDesktop: rows.filter((r) => r.recognizableDesktop).length,
    strongFidelityDesktop: rows.filter((r) => r.strongFidelityDesktop).length,
    meanFidelityDesktop: mean1(rows.map((r) => r.visualFidelityDesktop)),
    runtimeZeroErrors: rows.filter((r) => r.runtimeZeroErrors).length,
    interactionFunctionalDesktop: rows.filter((r) => r.interactionFunctionalDesktop).length,
    interactionStrictZeroErrorsDesktop: rows.filter((r) => r.interactionStrictZeroErrorsDesktop).length,
    journeyValidated,
    journeyPassed: rows.filter((r) => r.journeyStatus === "passed").length,
    journeyFailed: rows.filter((r) => r.journeyStatus === "failed").length,
    journeyBlockedExternal: rows.filter((r) => r.journeyStatus === "blocked-external").length,
  };
}

export function summarizeTaskBased(rows: TaskSiteEvaluation[]): TaskBasedSummaryMetrics {
  const reachable = rows.filter((r) => r.networkAvailable && !r.botChallengeOrAuthWall);
  const priority = rows.filter((r) => r.priority);
  return {
    scoringVersion: TASK_SCORING_VERSION,
    allSites: summarizeSlice(rows),
    matchedReachable: summarizeSlice(reachable),
    priority: summarizeSlice(priority),
    outcomes: {
      taskVerified: rows.filter((r) => r.outcome === "task-verified").length,
      interactiveClean: rows.filter((r) => r.outcome === "interactive-clean").length,
      interactiveWithLoadErrors: rows.filter((r) => r.outcome === "interactive-with-load-errors").length,
      visualOnly: rows.filter((r) => r.outcome === "visual-only").length,
      degraded: rows.filter((r) => r.outcome === "degraded").length,
      blockedExternal: rows.filter((r) => r.outcome === "blocked-external").length,
      failed: rows.filter((r) => r.outcome === "failed").length,
    },
  };
}

function fromLiveEvaluation(row: SiteEvaluation): TaskSiteInput {
  const tel = row.desktop.aux.telemetry;
  const probe = tel?.interactionProbe ?? null;
  return {
    rank: row.site.rank,
    id: row.site.id,
    priority: row.site.priority,
    category: row.site.category,
    networkAvailable: row.desktop.networkAvailable,
    botChallengeOrAuthWall: row.desktop.botChallengeOrAuthWall,
    auxOk: row.desktop.aux.ok,
    crashed: row.desktop.aux.crashed,
    timedOut: row.desktop.aux.timedOut,
    meaningfulDesktop: row.desktop.meaningfulRender,
    recognizableDesktop: row.desktop.recognizablyCorrect,
    visualFidelityDesktop: row.desktop.visualFidelityScore,
    legacyInteractiveUsability: row.desktop.interactiveUsability,
    chromeScrollWorked: row.desktop.chrome.chromeScrollWorked,
    chromeJsExceptions: row.desktop.chrome.jsExceptions.length,
    scriptsExecuted: tel?.scriptsExecuted ?? 0,
    scriptErrors: tel?.scriptErrors ?? 0,
    resourceFailures: tel?.resourceFailures ?? 0,
    probePresent: probe !== null,
    probeScrollStartY: probe?.scrollStartY ?? 0,
    probeScrollAfterY: probe?.scrollAfterY ?? 0,
    probeFocusableCount: probe?.focusableCount ?? 0,
    probeFocusedCount: probe?.focusedCount ?? 0,
    probeClickableCount: probe?.clickableCount ?? 0,
    probeClickedCount: probe?.clickedCount ?? 0,
    probeValidLinkHrefs: probe?.validLinkHrefs ?? 0,
    probeFormControlsProbed: probe?.formControlsProbed ?? 0,
    probeFormControlsUpdated: probe?.formControlsUpdated ?? 0,
    probePostInteractionErrors: probe?.postInteractionErrors ?? 0,
  };
}

export function buildDualSeriesFromLive(
  results: SiteEvaluation[],
  journeyStatusById?: Map<string, JourneyTaskStatus>,
): DualSeriesReport {
  const legacyMetrics = summarizeCorpus(results);
  const taskRows = results.map((row) =>
    evaluateTaskSiteInput(fromLiveEvaluation(row), journeyStatusById?.get(row.site.id) ?? "not-run"),
  );
  return {
    legacyScoringVersion: LEGACY_SCORING_VERSION,
    taskScoringVersion: TASK_SCORING_VERSION,
    legacyMetrics,
    taskBasedMetrics: summarizeTaskBased(taskRows),
    legacyRecomputedMatchesStored: true,
  };
}

function compactDesktop(site: JsonObject): JsonObject {
  return asObject(site.desktop, "site.desktop");
}

function compactNarrow(site: JsonObject): JsonObject {
  return asObject(site.narrow, "site.narrow");
}

function recomputeLegacyFromCompactSites(sites: JsonObject[]): CorpusSummaryMetrics {
  const totalSites = sites.length;
  const priority = sites.filter((s) => asBoolean(s.priority, "site.priority"));

  return {
    totalSites,
    prioritySites: priority.length,
    chromeNetworkAvailable: sites.filter((s) => asBoolean(compactDesktop(s).networkAvailable, "networkAvailable")).length,
    challengeOrAuthWalls: sites.filter((s) => asBoolean(compactDesktop(s).botChallengeOrAuthWall, "botChallengeOrAuthWall")).length,
    auxPngProducedDesktop: sites.filter((s) => asBoolean(compactDesktop(s).auxPngProduced, "auxPngProduced")).length,
    auxPngProducedNarrow: sites.filter((s) => asBoolean(compactNarrow(s).auxPngProduced, "auxPngProduced")).length,
    meaningfulRendersDesktop: sites.filter((s) => asBoolean(compactDesktop(s).meaningfulRender, "meaningfulRender")).length,
    meaningfulRendersNarrow: sites.filter((s) => asBoolean(compactNarrow(s).meaningfulRender, "meaningfulRender")).length,
    meaningfulRendersBoth: sites.filter(
      (s) =>
        asBoolean(compactDesktop(s).meaningfulRender, "desktop.meaningfulRender") &&
        asBoolean(compactNarrow(s).meaningfulRender, "narrow.meaningfulRender"),
    ).length,
    recognizablyCorrectDesktop: sites.filter((s) => asBoolean(compactDesktop(s).recognizablyCorrect, "recognizablyCorrect")).length,
    recognizablyCorrectNarrow: sites.filter((s) => asBoolean(compactNarrow(s).recognizablyCorrect, "recognizablyCorrect")).length,
    recognizablyCorrectBoth: sites.filter(
      (s) =>
        asBoolean(compactDesktop(s).recognizablyCorrect, "desktop.recognizablyCorrect") &&
        asBoolean(compactNarrow(s).recognizablyCorrect, "narrow.recognizablyCorrect"),
    ).length,
    interactionReadyDesktop: sites.filter(
      (s) => asString(compactDesktop(s).interactiveUsability, "interactiveUsability") === "headlessly-ready",
    ).length,
    meanVisualFidelityDesktop: mean1(sites.map((s) => asNumber(compactDesktop(s).visualFidelityScore, "visualFidelityScore"))),
    meanVisualFidelityNarrow: mean1(sites.map((s) => asNumber(compactNarrow(s).visualFidelityScore, "visualFidelityScore"))),
    priorityMeaningfulDesktop: priority.filter((s) => asBoolean(compactDesktop(s).meaningfulRender, "meaningfulRender")).length,
    priorityRecognizableDesktop: priority.filter((s) => asBoolean(compactDesktop(s).recognizablyCorrect, "recognizablyCorrect")).length,
    crashes: sites.filter(
      (s) =>
        optionalString(compactDesktop(s), "auxFailureCategory", "") === "engine-crash" ||
        optionalString(compactNarrow(s), "auxFailureCategory", "") === "engine-crash",
    ).length,
    timeouts: sites.filter(
      (s) =>
        optionalString(compactDesktop(s), "auxFailureCategory", "") === "engine-timeout" ||
        optionalString(compactNarrow(s), "auxFailureCategory", "") === "engine-timeout",
    ).length,
  };
}

function legacyMetricsEqual(a: CorpusSummaryMetrics, stored: JsonObject): boolean {
  const keys: Array<keyof CorpusSummaryMetrics> = [
    "totalSites",
    "prioritySites",
    "chromeNetworkAvailable",
    "challengeOrAuthWalls",
    "auxPngProducedDesktop",
    "auxPngProducedNarrow",
    "meaningfulRendersDesktop",
    "meaningfulRendersNarrow",
    "meaningfulRendersBoth",
    "recognizablyCorrectDesktop",
    "recognizablyCorrectNarrow",
    "recognizablyCorrectBoth",
    "interactionReadyDesktop",
    "meanVisualFidelityDesktop",
    "meanVisualFidelityNarrow",
    "priorityMeaningfulDesktop",
    "priorityRecognizableDesktop",
    "crashes",
    "timeouts",
  ];
  return keys.every((key) => stored[key] === a[key]);
}

export function rescoreCompactEvidence(
  report: JsonObject,
  journeyStatusById?: Map<string, JourneyTaskStatus>,
): DualSeriesReport {
  const rawSites = asArray(report.sites, "report.sites").map((s, idx) =>
    asObject(s, `report.sites[${idx}]`),
  );
  const storedMetrics = asObject(report.metrics, "report.metrics");
  const legacyMetrics = recomputeLegacyFromCompactSites(rawSites);

  const taskRows = rawSites.map((site) => {
    const id = asString(site.id, "site.id");
    const d = asObject(site.desktop, "site.desktop");
    const tel =
      d.auxTelemetry !== undefined && d.auxTelemetry !== null
        ? asObject(d.auxTelemetry, "site.desktop.auxTelemetry")
        : null;
    const rawProbe = d.auxInteractionProbe ?? tel?.interactionProbe ?? null;
    const probe =
      rawProbe !== undefined && rawProbe !== null
        ? asObject(rawProbe, "site.desktop.auxInteractionProbe")
        : null;
    const failCat = optionalString(d, "auxFailureCategory", "");

    const input: TaskSiteInput = {
      rank: asNumber(site.rank, "site.rank"),
      id,
      priority: asBoolean(site.priority, "site.priority"),
      category: asString(site.category, "site.category"),
      networkAvailable: asBoolean(d.networkAvailable, "desktop.networkAvailable"),
      botChallengeOrAuthWall: asBoolean(d.botChallengeOrAuthWall, "desktop.botChallengeOrAuthWall"),
      auxOk: asBoolean(d.auxOk, "desktop.auxOk"),
      crashed: failCat === "engine-crash",
      timedOut: failCat === "engine-timeout",
      meaningfulDesktop: asBoolean(d.meaningfulRender, "desktop.meaningfulRender"),
      recognizableDesktop: asBoolean(d.recognizablyCorrect, "desktop.recognizablyCorrect"),
      visualFidelityDesktop: asNumber(d.visualFidelityScore, "desktop.visualFidelityScore"),
      legacyInteractiveUsability: asString(d.interactiveUsability, "desktop.interactiveUsability"),
      chromeScrollWorked: optionalBoolean(d, "chromeScrollWorked", false),
      chromeJsExceptions: optionalNumber(d, "chromeJsExceptions", 0),
      scriptsExecuted: tel ? optionalNumber(tel, "scriptsExecuted", 0) : 0,
      scriptErrors: tel ? optionalNumber(tel, "scriptErrors", 0) : 0,
      resourceFailures: tel ? optionalNumber(tel, "resourceFailures", 0) : 0,
      probePresent: probe !== null,
      probeScrollStartY: probe ? optionalNumber(probe, "scrollStartY", 0) : 0,
      probeScrollAfterY: probe ? optionalNumber(probe, "scrollAfterY", 0) : 0,
      probeFocusableCount: probe ? optionalNumber(probe, "focusableCount", 0) : 0,
      probeFocusedCount: probe ? optionalNumber(probe, "focusedCount", 0) : 0,
      probeClickableCount: probe ? optionalNumber(probe, "clickableCount", 0) : 0,
      probeClickedCount: probe ? optionalNumber(probe, "clickedCount", 0) : 0,
      probeValidLinkHrefs: probe ? optionalNumber(probe, "validLinkHrefs", 0) : 0,
      probeFormControlsProbed: probe ? optionalNumber(probe, "formControlsProbed", 0) : 0,
      probeFormControlsUpdated: probe ? optionalNumber(probe, "formControlsUpdated", 0) : 0,
      probePostInteractionErrors: probe ? optionalNumber(probe, "postInteractionErrors", 0) : 0,
    };

    return evaluateTaskSiteInput(input, journeyStatusById?.get(id) ?? "not-run");
  });

  return {
    legacyScoringVersion: LEGACY_SCORING_VERSION,
    taskScoringVersion: TASK_SCORING_VERSION,
    legacyMetrics,
    taskBasedMetrics: summarizeTaskBased(taskRows),
    legacyRecomputedMatchesStored: legacyMetricsEqual(legacyMetrics, storedMetrics),
  };
}
