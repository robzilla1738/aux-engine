// Honest multi-metric compatibility scoring and root-cause clustering.

import type { AuxRunResult } from "./aux-runner.ts";
import type { ChromePageCapture } from "./cdp-oracle.ts";
import type { PixelComparison } from "./png-codec.ts";

export interface CorpusSite {
  rank: number;
  id: string;
  url: string;
  priority: boolean;
  category: string;
  tags: string[];
  interactiveProbe: string;
}

export interface ViewportSpec {
  name: string;
  width: number;
  height: number;
  dpr: number;
}

export type InteractiveUsability = "headlessly-ready" | "partial-static" | "blocked";

export interface ViewportEvaluation {
  viewport: ViewportSpec;
  chrome: ChromePageCapture;
  aux: AuxRunResult;
  comparison: PixelComparison | null;
  heatmapPath: string;
  networkAvailable: boolean;
  botChallengeOrAuthWall: boolean;
  auxPngProduced: boolean;
  meaningfulRender: boolean;
  meaningfulRejectReason: string;
  recognizablyCorrect: boolean;
  visualFidelityScore: number;
  interactiveUsability: InteractiveUsability;
  rootCauseBucket: string;
  rootCauseDetail: string;
}

export interface SiteEvaluation {
  site: CorpusSite;
  desktop: ViewportEvaluation;
  narrow: ViewportEvaluation;
  overallStatus: "recognizably-correct" | "meaningful-degraded" | "non-meaningful-png" | "failed" | "challenge-blocked";
  primaryRootCauseBucket: string;
  primaryRootCauseDetail: string;
  combinedVisualFidelity: number;
}

export interface RootCauseCluster {
  bucket: string;
  count: number;
  priorityCount: number;
  prioritySites: string[];
  sampleSites: string[];
  sampleErrors: string[];
  sampleReproCommand: string;
  ownerHint: "render-eng" | "runtime-net" | "shell-ui" | "external-gate";
}

export interface CorpusSummaryMetrics {
  totalSites: number;
  prioritySites: number;
  chromeNetworkAvailable: number;
  challengeOrAuthWalls: number;
  auxPngProducedDesktop: number;
  auxPngProducedNarrow: number;
  meaningfulRendersDesktop: number;
  meaningfulRendersNarrow: number;
  meaningfulRendersBoth: number;
  recognizablyCorrectDesktop: number;
  recognizablyCorrectNarrow: number;
  recognizablyCorrectBoth: number;
  interactionReadyDesktop: number;
  meanVisualFidelityDesktop: number;
  meanVisualFidelityNarrow: number;
  priorityMeaningfulDesktop: number;
  priorityRecognizableDesktop: number;
  crashes: number;
  timeouts: number;
}

function inferOwnerHint(bucket: string): "render-eng" | "runtime-net" | "shell-ui" | "external-gate" {
  if (bucket === "bot-challenge-or-auth-wall") return "external-gate";
  if (
    bucket.startsWith("layout-") ||
    bucket.startsWith("paint-") ||
    bucket.startsWith("style-") ||
    bucket.startsWith("svg-") ||
    bucket === "blank-or-collapsed-layout"
  ) {
    return "render-eng";
  }
  if (bucket === "engine-crash" || bucket === "engine-timeout") {
    return "runtime-net";
  }
  return "runtime-net";
}

export interface RootCauseLabel {
  bucket: string;
  detail: string;
}

function classifyViewportRootCause(
  chrome: ChromePageCapture,
  aux: AuxRunResult,
  comparison: PixelComparison | null,
  meaningfulRender: boolean,
  meaningfulRejectReason: string,
  botChallengeOrAuthWall: boolean,
): RootCauseLabel {
  if (botChallengeOrAuthWall) {
    if (!chrome.challengeDetected && !chrome.authWallDetected && aux.failureCategory === "bot-or-http-blocked") {
      return {
        bucket: "aux-http-blocked-chrome-ok",
        detail: `Aux blocked (${aux.failureSignature}) while Chrome got HTTP ${chrome.httpStatus}`,
      };
    }
    const why = chrome.challengeKind || (chrome.httpStatus > 0 ? `HTTP ${chrome.httpStatus}` : aux.failureSignature);
    return {
      bucket: "bot-challenge-or-auth-wall",
      detail: `Blocked by remote gate (${why})`,
    };
  }
  if (!aux.ok) {
    return {
      bucket: aux.failureCategory,
      detail: aux.failureSignature || aux.stderr.slice(0, 140),
    };
  }
  const tel = aux.telemetry;
  if (!meaningfulRender) {
    if (tel && tel.scriptErrors > 0 && tel.glyphRuns === 0) {
      return {
        bucket: "js-execution-failure-empty-dom",
        detail: `${meaningfulRejectReason}; ${tel.scriptErrors} script errors, ${tel.scriptsExecuted} scripts executed`,
      };
    }
    if (tel && tel.resourceFailures > 0 && tel.inertStylesheets > 0 && tel.glyphRuns === 0) {
      return {
        bucket: "subresource-fetch-failure-empty",
        detail: `${meaningfulRejectReason}; ${tel.resourceFailures} resource failures, ${tel.inertStylesheets} inert sheets`,
      };
    }
    if (chrome.wordCount >= 30 && tel && tel.glyphRuns === 0) {
      return {
        bucket: "missing-text-or-csr-unrendered",
        detail: `${meaningfulRejectReason} (Chrome words=${chrome.wordCount}, Aux glyphRuns=0, scripts=${tel.scriptsExecuted}, scriptErrors=${tel.scriptErrors})`,
      };
    }
    return {
      bucket: "blank-or-collapsed-layout",
      detail: meaningfulRejectReason,
    };
  }
  if (tel && tel.scriptErrors > 0) {
    return {
      bucket: "js-runtime-errors-degraded",
      detail: `${tel.scriptErrors}/${tel.scriptsExecuted} script errors`,
    };
  }
  if (tel && tel.resourceFailures > 0) {
    return {
      bucket: "subresource-failures-degraded",
      detail: `${tel.resourceFailures} resource failures (${tel.resourceTimeouts} timeouts), ${tel.inertStylesheets} inert sheets`,
    };
  }
  if (tel && tel.unsupportedSvgElements > 0) {
    return {
      bucket: "svg-unsupported-elements",
      detail: `${tel.unsupportedSvgElements} unsupported SVG elements`,
    };
  }
  if (tel && tel.droppedOutOfFlow > 10) {
    return {
      bucket: "layout-dropped-out-of-flow",
      detail: `${tel.droppedOutOfFlow} dropped out-of-flow subtrees`,
    };
  }
  if (comparison && comparison.ssim < 0.45) {
    return {
      bucket: "layout-visual-divergence",
      detail: `Low structural fidelity (SSIM=${comparison.ssim.toFixed(2)}, quadrantRatio=${comparison.quadrantCoverageRatio.toFixed(2)})`,
    };
  }
  return { bucket: "healthy-or-minor-diff", detail: "Rendered cleanly with minor visual diffs" };
}

export function evaluateViewport(
  viewport: ViewportSpec,
  chrome: ChromePageCapture,
  aux: AuxRunResult,
  comparison: PixelComparison | null,
  heatmapPath: string,
): ViewportEvaluation {
  const chromeHttpOk = chrome.ok && chrome.httpStatus >= 200 && chrome.httpStatus < 400;
  const botChallengeOrAuthWall =
    chrome.challengeDetected ||
    chrome.authWallDetected ||
    aux.failureCategory === "bot-or-http-blocked";

  const networkAvailable = chromeHttpOk && !botChallengeOrAuthWall;
  const auxPngProduced = aux.ok && comparison !== null;

  let meaningfulRender = false;
  let meaningfulRejectReason = "";

  if (!auxPngProduced || !comparison || !aux.telemetry) {
    meaningfulRejectReason = aux.failureSignature || "no-png-produced";
  } else if (botChallengeOrAuthWall) {
    meaningfulRejectReason = `challenge-or-auth-wall (${chrome.challengeKind || aux.failureSignature})`;
  } else if (chrome.consentOverlayDetected && comparison.actualStats.occupiedQuadrants <= 4) {
    meaningfulRejectReason = "consent-overlay-only";
  } else {
    const act = comparison.actualStats;
    const ref = comparison.referenceStats;
    const tel = aux.telemetry;
    if (act.nonBgRatio < 0.008 && ref.nonBgRatio >= 0.015) {
      meaningfulRejectReason = `blank-canvas (nonBg=${(act.nonBgRatio * 100).toFixed(2)}% vs Chrome ${(ref.nonBgRatio * 100).toFixed(2)}%)`;
    } else if (act.distinctColorBuckets < 3 && ref.distinctColorBuckets >= 6) {
      meaningfulRejectReason = `single-color-or-spinner (buckets=${act.distinctColorBuckets} vs Chrome ${ref.distinctColorBuckets})`;
    } else if (chrome.wordCount >= 20 && tel.glyphRuns === 0) {
      meaningfulRejectReason = `zero-text-rendered (Chrome words=${chrome.wordCount}, Aux glyphRuns=0)`;
    } else if (ref.occupiedQuadrants >= 6 && act.occupiedQuadrants <= 2) {
      meaningfulRejectReason = `logo-only-or-collapsed (quadrants=${act.occupiedQuadrants}/16 vs Chrome ${ref.occupiedQuadrants}/16)`;
    } else if (tel.displayItems < 3 && chrome.wordCount >= 10) {
      meaningfulRejectReason = `trivial-display-list (displayItems=${tel.displayItems})`;
    } else {
      meaningfulRender = true;
    }
  }

  let visualFidelityScore = 0;
  if (auxPngProduced && comparison) {
    const raw =
      (0.35 * comparison.ssim +
        0.25 * comparison.edgeSimilarity +
        0.20 * comparison.quadrantCoverageRatio +
        0.10 * comparison.colorHistogramSimilarity +
        0.10 * (1 - comparison.meanAbsError)) *
      100;
    const clamped = Math.max(0, Math.min(100, raw));
    visualFidelityScore = meaningfulRender ? Math.round(clamped * 10) / 10 : Math.min(24, Math.round(clamped * 10) / 10);
  }

  const tel = aux.telemetry;
  const recognizablyCorrect =
    meaningfulRender &&
    !botChallengeOrAuthWall &&
    comparison !== null &&
    tel !== null &&
    visualFidelityScore >= 55 &&
    comparison.ssim >= 0.45 &&
    comparison.quadrantCoverageRatio >= 0.55 &&
    tel.droppedOutOfFlow <= Math.max(20, tel.resolvedElements * 0.25);

  let interactiveUsability: InteractiveUsability = "blocked";
  if (meaningfulRender && tel && !aux.crashed && !aux.timedOut && !botChallengeOrAuthWall) {
    const probe = tel.interactionProbe;
    if (tel.scriptErrors > 0 || (probe !== null && probe.postInteractionErrors > 0)) {
      interactiveUsability = "blocked";
    } else if (probe !== null) {
      const scrollOk = !chrome.chromeScrollWorked || probe.scrollAfterY > probe.scrollStartY;
      const totalInteractive = probe.focusableCount + probe.clickableCount + probe.formControlsProbed;
      const totalResponded = probe.focusedCount + probe.clickedCount + probe.formControlsUpdated;
      const controlsOk = totalInteractive === 0 || totalResponded > 0 || probe.validLinkHrefs > 0;
      interactiveUsability = scrollOk && controlsOk ? "headlessly-ready" : "partial-static";
    } else if (tel.resourceFailures === 0 && (tel.scriptsExecuted > 0 || chrome.jsExceptions.length === 0)) {
      interactiveUsability = "headlessly-ready";
    } else {
      interactiveUsability = "partial-static";
    }
  }

  const root = classifyViewportRootCause(
    chrome,
    aux,
    comparison,
    meaningfulRender,
    meaningfulRejectReason,
    botChallengeOrAuthWall,
  );

  return {
    viewport,
    chrome,
    aux,
    comparison,
    heatmapPath,
    networkAvailable,
    botChallengeOrAuthWall,
    auxPngProduced,
    meaningfulRender,
    meaningfulRejectReason,
    recognizablyCorrect,
    visualFidelityScore,
    interactiveUsability,
    rootCauseBucket: root.bucket,
    rootCauseDetail: root.detail,
  };
}

export function evaluateSite(
  site: CorpusSite,
  desktop: ViewportEvaluation,
  narrow: ViewportEvaluation,
): SiteEvaluation {
  let overallStatus: SiteEvaluation["overallStatus"] = "failed";
  if (desktop.botChallengeOrAuthWall && !desktop.meaningfulRender) {
    overallStatus = "challenge-blocked";
  } else if (desktop.recognizablyCorrect && narrow.recognizablyCorrect) {
    overallStatus = "recognizably-correct";
  } else if (desktop.meaningfulRender) {
    overallStatus = "meaningful-degraded";
  } else if (desktop.auxPngProduced) {
    overallStatus = "non-meaningful-png";
  }

  const combinedVisualFidelity =
    Math.round(((desktop.visualFidelityScore + narrow.visualFidelityScore) / 2) * 10) / 10;

  return {
    site,
    desktop,
    narrow,
    overallStatus,
    primaryRootCauseBucket: desktop.rootCauseBucket,
    primaryRootCauseDetail: desktop.rootCauseDetail,
    combinedVisualFidelity,
  };
}

function mean(nums: number[]): number {
  return nums.length === 0 ? 0 : Math.round((nums.reduce((a, b) => a + b, 0) / nums.length) * 10) / 10;
}

export function summarizeCorpus(results: SiteEvaluation[]): CorpusSummaryMetrics {
  const totalSites = results.length;
  const priority = results.filter((r) => r.site.priority);

  return {
    totalSites,
    prioritySites: priority.length,
    chromeNetworkAvailable: results.filter((r) => r.desktop.networkAvailable).length,
    challengeOrAuthWalls: results.filter((r) => r.desktop.botChallengeOrAuthWall).length,
    auxPngProducedDesktop: results.filter((r) => r.desktop.auxPngProduced).length,
    auxPngProducedNarrow: results.filter((r) => r.narrow.auxPngProduced).length,
    meaningfulRendersDesktop: results.filter((r) => r.desktop.meaningfulRender).length,
    meaningfulRendersNarrow: results.filter((r) => r.narrow.meaningfulRender).length,
    meaningfulRendersBoth: results.filter((r) => r.desktop.meaningfulRender && r.narrow.meaningfulRender).length,
    recognizablyCorrectDesktop: results.filter((r) => r.desktop.recognizablyCorrect).length,
    recognizablyCorrectNarrow: results.filter((r) => r.narrow.recognizablyCorrect).length,
    recognizablyCorrectBoth: results.filter((r) => r.desktop.recognizablyCorrect && r.narrow.recognizablyCorrect).length,
    interactionReadyDesktop: results.filter((r) => r.desktop.interactiveUsability === "headlessly-ready").length,
    meanVisualFidelityDesktop: mean(results.map((r) => r.desktop.visualFidelityScore)),
    meanVisualFidelityNarrow: mean(results.map((r) => r.narrow.visualFidelityScore)),
    priorityMeaningfulDesktop: priority.filter((r) => r.desktop.meaningfulRender).length,
    priorityRecognizableDesktop: priority.filter((r) => r.desktop.recognizablyCorrect).length,
    crashes: results.filter((r) => r.desktop.aux.crashed || r.narrow.aux.crashed).length,
    timeouts: results.filter((r) => r.desktop.aux.timedOut || r.narrow.aux.timedOut).length,
  };
}

export function buildRootCauseClusters(results: SiteEvaluation[]): RootCauseCluster[] {
  const groups = new Map<string, SiteEvaluation[]>();
  for (const row of results) {
    if (row.primaryRootCauseBucket === "healthy-or-minor-diff") continue;
    const list = groups.get(row.primaryRootCauseBucket) ?? [];
    list.push(row);
    groups.set(row.primaryRootCauseBucket, list);
  }

  const clusters: RootCauseCluster[] = [];
  for (const [bucket, items] of groups.entries()) {
    const priorityItems = items.filter((r) => r.site.priority);
    const sampleErrors: string[] = [];
    for (const item of items) {
      const detail = item.primaryRootCauseDetail;
      if (detail && !sampleErrors.includes(detail) && sampleErrors.length < 5) {
        sampleErrors.push(`${item.site.id}: ${detail}`);
      }
    }
    const lead = priorityItems[0] ?? items[0];
    clusters.push({
      bucket,
      count: items.length,
      priorityCount: priorityItems.length,
      prioritySites: priorityItems.map((r) => r.site.url),
      sampleSites: items.slice(0, 8).map((r) => r.site.id),
      sampleErrors,
      sampleReproCommand: lead.desktop.aux.reproCommand,
      ownerHint: inferOwnerHint(bucket),
    });
  }

  clusters.sort((a, b) => {
    if (b.priorityCount !== a.priorityCount) return b.priorityCount - a.priorityCount;
    return b.count - a.count;
  });
  return clusters;
}
