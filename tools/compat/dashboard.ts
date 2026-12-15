// Self-contained local HTML dashboard generator for Aux Engine Compatibility Lab.

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

import {
  asArray,
  asNumber,
  asObject,
  asString,
  optionalNumber,
  parseJsonValue,
} from "./json-schema.ts";
import type {
  CorpusSummaryMetrics,
  RootCauseCluster,
  SiteEvaluation,
  ViewportEvaluation,
} from "./scoring.ts";

interface TrendPoint {
  label: string;
  timestamp: string;
  meaningfulDesktop: number;
  recognizableDesktop: number;
  totalSites: number;
  meanFidelityDesktop: number;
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

function loadHistoryTrends(evidenceDir: string): TrendPoint[] {
  if (!existsSync(evidenceDir)) return [];
  const files = readdirSync(evidenceDir)
    .filter((name) => name.endsWith(".json") && name !== "corpus-100.json")
    .toSorted();
  const points: TrendPoint[] = [];
  for (const file of files) {
    try {
      const parsed = asObject(
        parseJsonValue(readFileSync(join(evidenceDir, file), "utf8"), file),
        file,
      );
      if (parsed.metrics === undefined || parsed.metrics === null) continue;
      const metrics = asObject(parsed.metrics, `${file}.metrics`);
      points.push({
        label: file.replace(/\.json$/, ""),
        timestamp: parsed.generatedAt ? asString(parsed.generatedAt, "generatedAt") : "",
        meaningfulDesktop: asNumber(metrics.meaningfulRendersDesktop, "meaningfulRendersDesktop"),
        recognizableDesktop: asNumber(metrics.recognizablyCorrectDesktop, "recognizablyCorrectDesktop"),
        totalSites: asNumber(metrics.totalSites, "totalSites"),
        meanFidelityDesktop: asNumber(metrics.meanVisualFidelityDesktop, "meanVisualFidelityDesktop"),
      });
    } catch {
      // Skip non-summary JSON files cleanly.
    }
  }
  return points;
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
): string {
  const trends = loadHistoryTrends(evidenceDir);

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
        <td>${escapeHtml(t.timestamp)}</td>
        <td class="num">${t.meaningfulDesktop} / ${t.totalSites}</td>
        <td class="num">${t.recognizableDesktop} / ${t.totalSites}</td>
        <td class="num">${t.meanFidelityDesktop.toFixed(1)}</td>
      </tr>
    `,
    )
    .join("\n");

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
      ? `<h2>Progression History (evidence/compat-lab/)</h2>
      <table>
        <thead>
          <tr><th>Snapshot</th><th>Generated</th><th class="num">Meaningful (Desktop)</th><th class="num">Recognizably Correct</th><th class="num">Mean Fidelity</th></tr>
        </thead>
        <tbody>${trendRows}</tbody>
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
