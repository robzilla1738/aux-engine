// Self-contained local HTML dashboard generator for Aux Engine Compatibility Lab.

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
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

interface WaveSiteCompact {
  id: string;
  networkAvailable: boolean;
  meaningfulDesktop: boolean;
  recognizableDesktop: boolean;
  readyDesktop: boolean;
}

interface TrendPoint {
  label: string;
  timestamp: string;
  engineSha: string;
  meaningfulDesktop: number;
  recognizableDesktop: number;
  strongFidelityDesktop: number;
  totalSites: number;
  reachableSites: number;
  meanFidelityDesktop: number;
  legacyReadyDesktop: number;
  v2FunctionalProbeDesktop: number;
  sitesById: Map<string, WaveSiteCompact>;
}

interface WaveTransitionRow {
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

function parseCompactSitesMap(raw: JsonObject): Map<string, WaveSiteCompact> {
  const map = new Map<string, WaveSiteCompact>();
  const rawSites = asArray(raw.sites, "sites");
  for (const item of rawSites) {
    const s = asObject(item, "site");
    const d = asObject(s.desktop, "site.desktop");
    const id = asString(s.id, "site.id");
    map.set(id, {
      id,
      networkAvailable: asBoolean(d.networkAvailable, "desktop.networkAvailable"),
      meaningfulDesktop: asBoolean(d.meaningfulRender, "desktop.meaningfulRender"),
      recognizableDesktop: asBoolean(d.recognizablyCorrect, "desktop.recognizablyCorrect"),
      readyDesktop: asString(d.interactiveUsability, "desktop.interactiveUsability") === "headlessly-ready",
    });
  }
  return map;
}

function loadHistoryTrends(evidenceDir: string): TrendPoint[] {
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
        timestamp: optionalString(parsed, "generatedAt", ""),
        engineSha: optionalString(parsed, "engineSha", ""),
        meaningfulDesktop: legacy.meaningfulRendersDesktop,
        recognizableDesktop: legacy.recognizablyCorrectDesktop,
        strongFidelityDesktop: v2.allSites.strongFidelityDesktop,
        totalSites: legacy.totalSites,
        reachableSites: v2.matchedReachable.denominator,
        meanFidelityDesktop: legacy.meanVisualFidelityDesktop,
        legacyReadyDesktop: legacy.interactionReadyDesktop,
        v2FunctionalProbeDesktop: v2.allSites.interactionFunctionalDesktop,
        sitesById: parseCompactSitesMap(parsed),
      });
    } catch {
      // Skip non-compat-lab summary JSON files cleanly.
    }
  }
  return points;
}

function isOrderedWave100(point: TrendPoint): boolean {
  if (point.totalSites !== 100) return false;
  return point.label.startsWith("baseline-100-clean") || /^wave\d+-100/.test(point.label);
}

function waveSortOrder(label: string): number {
  if (label.startsWith("baseline-100-clean")) return 0;
  const match = /^wave(\d+)-100/.exec(label);
  return match ? Number(match[1]) : 999;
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
): string {
  if (nativeReports.length === 0) {
    return `
  <h2>Native Window Verification (ae-shell — Separate from Headless)</h2>
  <div class="subtitle">
    No native journey reports (<code>${NATIVE_JOURNEY_REPORT_SCHEMA}</code>) found yet in <code>evidence/compat-lab/</code>.
    Native window journeys are always tracked separately from headless <code>ae-shell-headless</code> scores.
  </div>`;
  }

  const headlessById = new Map(headlessResults.map((r) => [r.site.id, r]));
  const summaryRows = nativeReports
    .map((report) => {
      const s = summarizeNativeJourneyReport(report);
      const passedOnRec = report.journeys.filter((j) => {
        if (j.status !== "passed") return false;
        const h = headlessById.get(j.id);
        return h !== undefined && h.desktop.recognizablyCorrect;
      }).length;
      return `
      <tr>
        <td><b>${escapeHtml(report.runLabel)}</b></td>
        <td><code>${escapeHtml(report.engineSha.slice(0, 9))}</code> · ${escapeHtml(report.shellTarget)}</td>
        <td class="num">${s.allPassed} / ${s.allDenominator}</td>
        <td class="num">${s.matchedReachablePassed} / ${s.matchedReachableDenominator} (${s.matchedReachablePassRatePct.toFixed(1)}%)</td>
        <td class="num">${headlessById.size > 0 ? `${passedOnRec} / ${s.allDenominator}` : "n/a"}</td>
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
      const h = headlessById.get(n.id);
      const hTel = h?.desktop.aux.telemetry;
      const hSummary = h
        ? `${h.overallStatus} · fid=${h.desktop.visualFidelityScore.toFixed(1)} · scripts=${hTel?.scriptsExecuted ?? 0} (err=${hTel?.scriptErrors ?? 0})`
        : "not in current headless run";
      const scriptParity =
        h && hTel
          ? hTel.scriptErrors === n.scriptErrors && hTel.scriptsExecuted === n.scriptsExecuted
            ? '<span class="badge badge-pass">Parity</span>'
            : `<span class="badge badge-warn">Δ scripts=${formatSignedDelta(n.scriptsExecuted - hTel.scriptsExecuted)}, err=${formatSignedDelta(n.scriptErrors - hTel.scriptErrors)}</span>`
          : '<span class="cat-tag">n/a</span>';
      return `
      <tr>
        <td><b>${escapeHtml(n.id)}</b>${n.priority ? ' <span class="prio-tag">PRIORITY</span>' : ""}</td>
        <td><code>${escapeHtml(n.status)}</code> · render=${n.renderOk ? "ok" : "fail"} · nav=${n.navigationOk ? "ok" : "fail"} · input=${n.inputOk ? "ok" : "fail"}</td>
        <td class="num">${n.scriptsExecuted} / ${n.scriptErrors}</td>
        <td>${escapeHtml(hSummary)}</td>
        <td>${scriptParity}</td>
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
        <th>Engine SHA / Target</th>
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
  <h3>Native vs Headless Parity (${escapeHtml(latest.runLabel)})</h3>
  <table>
    <thead>
      <tr>
        <th>Site</th>
        <th>Native Window Result</th>
        <th class="num">Native Scripts / Err</th>
        <th>Headless Result (Current Run)</th>
        <th>Script Parity</th>
        <th>Detail</th>
      </tr>
    </thead>
    <tbody>${parityRows}</tbody>
  </table>`;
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
      <div class="repro"><code>${escapeHtml(vp.aux.reproCommand)}</code></div>
    </div>
  `;
}

function pct(n: number, d: number): string {
  return d > 0 ? `${((n / d) * 100).toFixed(1)}%` : "0.0%";
}

function formatSignedDelta(delta: number, digits = 0): string {
  const fixed = delta.toFixed(digits);
  return delta > 0 ? `+${fixed}` : fixed;
}

function statusRank(status: string): number {
  if (status === "recognizably-correct") return 4;
  if (status === "meaningful-degraded") return 3;
  if (status === "non-meaningful-png") return 2;
  if (status === "challenge-blocked") return 1;
  return 0;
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
): string {
  const trends = loadHistoryTrends(evidenceDir);
  const transitions = buildWaveTransitions(trends);
  const taskMetrics = taskBasedMetricsOverride ?? buildDualSeriesFromLive(results).taskBasedMetrics;
  const nativeReports = nativeReportsOverride ?? loadNativeJourneyReportsFromDir(evidenceDir);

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
        <td><code>${escapeHtml(c.sampleReproCommand)}</code></td>
      </tr>
    `,
    )
    .join("\n");

  const trendRows = trends
    .map(
      (t) => `
      <tr>
        <td>${escapeHtml(t.label)}</td>
        <td>${escapeHtml(t.timestamp)}${t.engineSha ? ` · <code>${escapeHtml(t.engineSha.slice(0, 9))}</code>` : ""}</td>
        <td class="num">${t.meaningfulDesktop} / ${t.totalSites}</td>
        <td class="num">${t.recognizableDesktop} / ${t.totalSites}</td>
        <td class="num">${t.strongFidelityDesktop} / ${t.totalSites}</td>
        <td class="num">${t.meanFidelityDesktop.toFixed(1)}</td>
        <td class="num">${t.v2FunctionalProbeDesktop} / ${t.totalSites}</td>
        <td class="num">${t.legacyReadyDesktop} / ${t.totalSites}</td>
        <td class="num">${t.reachableSites} / ${t.totalSites}</td>
      </tr>
    `,
    )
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

  const nativeSectionHtml = renderNativeSection(nativeReports, results);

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
  h1, h2 { margin: 0 0 12px; font-weight: 600; }
  h1 { font-size: 22px; }
  h2 { font-size: 16px; margin-top: 26px; color: #cfd8e3; }
  .subtitle { color: var(--muted); margin-bottom: 18px; }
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
  .filters button {
    background: var(--panel); color: var(--text); border: 1px solid var(--border);
    padding: 6px 12px; border-radius: 6px; cursor: pointer; font-size: 12px;
  }
  .filters button.active { border-color: var(--accent); color: var(--accent); }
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
  .repro { margin-top: 6px; }
  .err-list div { margin-bottom: 3px; font-size: 11px; color: #cbd4e0; }
</style>
</head>
<body>
  <h1>Aux Engine Real-World Compatibility Lab</h1>
  <div class="subtitle">
    Run: <b>${escapeHtml(runLabel)}</b> · Generated: ${escapeHtml(generatedAt)} · Oracle: Chrome for Testing ${escapeHtml(chromeVersion)} ·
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
      <div class="kpi-sub">Out of ${metrics.prioritySites} priority sites</div>
    </div>
    <div class="kpi">
      <div class="kpi-label">Mean Visual Fidelity</div>
      <div class="kpi-val">${metrics.meanVisualFidelityDesktop.toFixed(1)}</div>
      <div class="kpi-sub">Desktop (Narrow: ${metrics.meanVisualFidelityNarrow.toFixed(1)})</div>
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
      <div class="kpi-sub">Zero script/resource errors on meaningful renders</div>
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

  ${nativeSectionHtml}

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

  ${
    trends.length > 0
      ? `<h2>Progression History — Dual Series (evidence/compat-lab/)</h2>
      <table>
        <thead>
          <tr>
            <th>Snapshot</th>
            <th>Generated / SHA</th>
            <th class="num">Meaningful</th>
            <th class="num">Recognizable</th>
            <th class="num">Strong (&ge;80)</th>
            <th class="num">Mean Fid</th>
            <th class="num">v2 Func Probe</th>
            <th class="num">v1 Strict Ready</th>
            <th class="num">Reachable</th>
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
  </script>
</body>
</html>
`;
  const outPath = join(outDir, "dashboard.html");
  writeFileSync(outPath, html);
  return outPath;
}
