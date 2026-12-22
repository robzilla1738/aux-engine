// Deterministic Markdown rendering for docs/STATUS.md from scoreboard data.
//
// The generated status intentionally excludes the current git tip SHA so the
// same receipts always render identical bytes; current-tip matching lives in
// the machine-readable dashboard JSON where the engine tip is recorded.

import {
  STATUS_TIP_NOTE,
  type GateResult,
  type MetricRow,
  type RegressionEntry,
  type ScoreboardDashboard,
} from "./model.ts";

export const REQUIRED_TEMPLATE_TOKENS = [
  "SCOREBOARD_SUMMARY",
  "SPEC_NORTH_STAR",
  "OTHER_GATES",
  "CI_AND_VERIFICATION",
  "MEASURED_RENDERING",
  "FULL_TEST262_RUN",
  "JAVASCRIPT_CALL_OPTIMIZATION",
  "WEB_PLATFORM_CONFORMANCE",
  "LIVE_SITE_RENDERING_BREADTH",
  "INTERACTIVE_SHELL_AND_PERF",
  "BENCHMARKS_AND_PAGE_LOAD",
  "REGRESSIONS",
  "FAILURE_QUEUE",
  "UNMEASURED_GATES",
] as const;

function formatInteger(value: number): string {
  const raw = String(Math.trunc(value));
  const negative = raw.startsWith("-");
  const digits = negative ? raw.slice(1) : raw;
  let out = "";
  for (let index = 0; index < digits.length; index++) {
    if (index > 0 && (digits.length - index) % 3 === 0) out += ",";
    out += digits[index];
  }
  return negative ? `-${out}` : out;
}

function formatNumber(value: number): string {
  if (Number.isInteger(value)) return formatInteger(value);
  const fixed = value.toFixed(3);
  const trimmed = fixed.replace(/0+$/u, "").replace(/\.$/u, "");
  return trimmed.includes(".") ? trimmed : `${trimmed}.0`;
}

function cell(value: string): string {
  let sanitized = "";
  for (const character of value) {
    const code = character.codePointAt(0) ?? 32;
    sanitized += code < 32 || code === 127 ? " " : character;
  }
  return sanitized.replaceAll("|", "\\|");
}

function shortCell(value: string, limit: number): string {
  const compact = cell(value).replace(/\s+/gu, " ").trim();
  return compact.length > limit ? `${compact.slice(0, limit - 1)}…` : compact;
}

function receiptCell(gate: GateResult): string {
  if (gate.receiptPath === null) return "—";
  if (gate.receiptPath.includes(",")) return gate.receiptPath.split(",").map((path) => `\`${path}\``).join("<br>");
  return `[${gate.receiptPath}](../${gate.receiptPath})`;
}

function engineShaCell(gate: GateResult): string {
  if (gate.receiptEngineSha === null) return "not stamped";
  return `\`${gate.receiptEngineSha}\``;
}

function renderGateTable(gates: GateResult[], emptyMessage: string): string {
  if (gates.length === 0) return emptyMessage;
  const rows = gates.map(
    (gate) =>
      `| ${cell(gate.title)} | \`${gate.status}\` | ${cell(gate.summary)} | ${receiptCell(gate)} | ${engineShaCell(gate)} |`,
  );
  return [
    "| Gate | Status | Result | Receipt | Receipt engine SHA |",
    "| --- | --- | --- | --- | --- |",
    ...rows,
  ].join("\n");
}

function renderMetricTable(rows: MetricRow[], emptyMessage: string): string {
  if (rows.length === 0) return emptyMessage;
  const lines = rows.map((row) => {
    const unit = row.unit.length > 0 ? ` ${row.unit}` : "";
    const sha = row.engineSha.length > 0 ? `\`${row.engineSha}\`` : "not stamped";
    return `| ${cell(row.label)} | ${formatNumber(row.value)}${cell(unit)} | ${row.direction} | [${row.receiptPath}](../${row.receiptPath}) | ${sha} |`;
  });
  return [
    "| Metric | Value | Direction | Receipt | Receipt engine SHA |",
    "| --- | ---: | --- | --- | --- |",
    ...lines,
  ].join("\n");
}

function renderScoreboardSummary(dashboard: ScoreboardDashboard): string {
  const counts = dashboard.summary.gateCounts;
  const pendingPart = counts.pending > 0 ? `, **${counts.pending} pending**` : "";
  const lines = [
    `Generated from **${formatInteger(dashboard.summary.receiptCount)}** evidence receipt${dashboard.summary.receiptCount === 1 ? "" : "s"}. Gate states: **${counts.pass} pass**, **${counts.fail} fail**, **${counts.unrun} unrun**, **${counts.stale} stale**, **${counts.inconclusive} inconclusive**, **${counts.unmeasured} unmeasured**${pendingPart}. Receipt-backed regressions: **${dashboard.summary.regressionCount}**. Ranked failures: **${dashboard.summary.failureCount}**. Parse errors: **${dashboard.summary.parseErrorCount}**.`,
    "",
    STATUS_TIP_NOTE,
    "",
    "The machine-readable dashboard JSON records `engineTipSha`, each gate's `tipMatch` (`match`, `ancestor-clean`, `mismatch`, `missing`, or `unmeasured`), `reconciliationErrors`, and every ranked failure.",
  ];
  if (dashboard.parseErrors.length > 0) {
    lines.push("", "### Receipt parse errors", "");
    for (const error of dashboard.parseErrors) lines.push(`- \`${error}\``);
  }
  return lines.join("\n");
}

function renderSpecNorthStar(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates
    .filter((gate) => gate.specRow !== null)
    .toSorted((a, b) => (a.specRow ?? "").localeCompare(b.specRow ?? ""));
  if (gates.length === 0) return "No SPEC.md §1 north-star gates are configured.";
  const rows = gates.map(
    (gate) =>
      `| ${cell(gate.specRow ?? gate.id)} | \`${gate.id}\` | \`${gate.status}\` | ${cell(gate.summary)} | ${receiptCell(gate)} | ${engineShaCell(gate)} |`,
  );
  return [
    "| SPEC.md §1 row | Gate ID | Status | Result | Receipt | Receipt engine SHA |",
    "| --- | --- | --- | --- | --- | --- |",
    ...rows,
  ].join("\n");
}

function renderOtherGates(dashboard: ScoreboardDashboard): string {
  const shown = new Set<string>();
  for (const gate of dashboard.gates) {
    const special =
      gate.specRow !== null ||
      gate.category === "ci" ||
      gate.id.startsWith("reftest/") ||
      gate.id.startsWith("wpt/css/") ||
      gate.id.startsWith("test262/") ||
      gate.id.startsWith("wpt/") ||
      gate.id.startsWith("wpt-idlharness/") ||
      gate.id.startsWith("wpt-rows/") ||
      gate.id.startsWith("compat-lab/") ||
      gate.id.startsWith("native-journeys/") ||
      gate.id.startsWith("compat-interaction/") ||
      gate.id.startsWith("perf-lab/") ||
      gate.id.startsWith("perf-rss/");
    if (!special) shown.add(gate.id);
  }
  const gates = dashboard.gates.filter((gate) => shown.has(gate.id));
  if (gates.length === 0) return "No additional receipt-backed gates are recorded.";
  return renderGateTable(gates, "No additional receipt-backed gates are recorded.");
}

function renderCiSection(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter((gate) => gate.category === "ci");
  return [
    renderGateTable(gates, "No CI verification receipt is recorded."),
    "",
    "#### CI measurements",
    "",
    renderMetricTable(dashboard.metrics.ci, "No CI numeric measurements are recorded."),
  ].join("\n");
}

function renderRenderingSection(dashboard: ScoreboardDashboard): string {
  const renderingGates = dashboard.gates.filter(
    (gate) => gate.id.startsWith("reftest/") || gate.id.startsWith("wpt/css/"),
  );
  const pixelRows = dashboard.metrics.conformance.filter(
    (row) => row.id.startsWith("reftest.") || row.id.startsWith("wpt.css/"),
  );
  return [
    renderGateTable(renderingGates, "No rendering receipt is recorded."),
    "",
    "#### Rendering measurements",
    "",
    renderMetricTable(pixelRows, "No rendering numeric measurements are recorded."),
  ].join("\n");
}

function renderFullTest262Section(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter((gate) => gate.id.startsWith("test262/full/"));
  const rows = dashboard.metrics.conformance.filter(
    (row) => row.id.startsWith("test262.full."),
  );
  return [
    renderGateTable(gates, "No full-corpus Test262 receipt is recorded."),
    "",
    "#### Full-corpus Test262 measurements",
    "",
    renderMetricTable(rows, "No full-corpus Test262 numeric measurements are recorded."),
  ].join("\n");
}

function renderSubsetTest262Section(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter((gate) => gate.id.startsWith("test262/subset/"));
  const rows = dashboard.metrics.conformance.filter((row) => row.id.startsWith("test262.") && !row.id.startsWith("test262.full."));
  return [
    "Subset receipts measure specific directories and never replace the whole-corpus denominators.",
    "",
    renderGateTable(gates, "No Test262 subset receipt is recorded."),
    "",
    "#### Subset Test262 measurements",
    "",
    renderMetricTable(rows, "No Test262 subset numeric measurements are recorded."),
  ].join("\n");
}

function renderWebPlatformSection(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter(
    (gate) => gate.id.startsWith("wpt/") || gate.id.startsWith("wpt-idlharness/") || gate.id.startsWith("wpt-rows/"),
  );
  const rows = dashboard.metrics.conformance.filter(
    (row) =>
      row.id.startsWith("wpt.") ||
      row.id.startsWith("wpt-idlharness.") ||
      row.id.startsWith("wpt-rows."),
  );
  return [
    renderGateTable(gates, "No WPT web-platform receipt is recorded."),
    "",
    "#### Web-platform measurements",
    "",
    renderMetricTable(rows, "No web-platform numeric measurements are recorded."),
  ].join("\n");
}

function renderLiveSiteSection(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter(
    (gate) =>
      gate.id.startsWith("compat-lab/") ||
      gate.id.startsWith("native-journeys/") ||
      gate.id.startsWith("compat-interaction/"),
  );
  return renderGateTable(gates, "No live-site compatibility receipt is recorded.");
}

function renderPerfSection(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter(
    (gate) =>
      gate.id.startsWith("perf-lab/") ||
      gate.id.startsWith("perf-rss/"),
  );
  return renderGateTable(gates, "No local performance receipt is recorded.");
}

function renderBenchmarksSection(dashboard: ScoreboardDashboard): string {
  return [
    "#### Compatibility and benchmark numbers",
    "",
    renderMetricTable(dashboard.metrics.benchmarks, "No benchmark numeric measurements are recorded."),
    "",
    "#### Page-load numbers",
    "",
    renderMetricTable(dashboard.metrics.pageLoad, "No page-load numeric measurements are recorded."),
    "",
    "#### Performance, memory, and energy numbers",
    "",
    renderMetricTable(dashboard.metrics.performance, "No performance numeric measurements are recorded."),
  ].join("\n");
}

function renderRegressions(dashboard: ScoreboardDashboard): string {
  if (dashboard.regressions.length === 0) {
    return "No receipt-backed regressions were detected against recorded baselines.";
  }
  const rows = dashboard.regressions.map((regression: RegressionEntry) => {
    return `| \`${regression.gateId}\` | ${cell(regression.kind)} | ${cell(regression.subject)} | ${cell(regression.previous)} → ${cell(regression.current)} | ${cell(regression.detail)} |`;
  });
  return [
    `**${dashboard.regressions.length} regression${dashboard.regressions.length === 1 ? "" : "s"} block merge.**`,
    "",
    "| Gate | Kind | Subject | Previous → Current | Detail |",
    "| --- | --- | --- | --- | --- |",
    ...rows,
  ].join("\n");
}

function renderFailureQueue(dashboard: ScoreboardDashboard): string {
  if (dashboard.failureQueue.length === 0) return "No failures are present in the selected receipts.";
  const top = dashboard.failureQueue.slice(0, 50);
  const lines = [
    `Showing the top ${top.length} of ${dashboard.failureQueue.length} ranked failures. Ranking orders by blocked tests descending, then blocked sites descending, then failure id.`,
    "",
    "| Rank | Tests blocked | Sites blocked | Priority | Owner | Gate | Failure |",
    "| ---: | ---: | ---: | --- | --- | --- | --- |",
  ];
  for (const failure of top) {
    lines.push(
      `| ${failure.rank} | ${formatInteger(failure.testsBlocked)} | ${formatInteger(failure.sitesBlocked)} | ${failure.priority ? "yes" : "no"} | ${cell(failure.owner)} | \`${failure.gateId}\` | ${shortCell(failure.detail, 320)} |`,
    );
  }
  lines.push("", "The complete ranked queue is stored in the machine-readable dashboard JSON.");
  return lines.join("\n");
}

function renderUnmeasuredGates(dashboard: ScoreboardDashboard): string {
  const gates = dashboard.gates.filter(
    (gate) =>
      gate.status === "unmeasured" ||
      gate.status === "unrun" ||
      gate.status === "inconclusive" ||
      gate.status === "pending",
  );
  if (gates.length === 0) return "Every catalogued gate has a pass, fail, or stale receipt.";
  const rows = gates.map(
    (gate) =>
      `| ${cell(gate.title)} | \`${gate.status}\` | ${cell(gate.summary)} | ${receiptCell(gate)} |`,
  );
  return [
    "These gates are not currently claimed as met:",
    "",
    "| Gate | Status | Detail | Receipt |",
    "| --- | --- | --- | --- |",
    ...rows,
  ].join("\n");
}

export function renderStatus(dashboard: ScoreboardDashboard, template: string): string {
  const sections: Record<(typeof REQUIRED_TEMPLATE_TOKENS)[number], string> = {
    SCOREBOARD_SUMMARY: renderScoreboardSummary(dashboard),
    SPEC_NORTH_STAR: renderSpecNorthStar(dashboard),
    OTHER_GATES: renderOtherGates(dashboard),
    CI_AND_VERIFICATION: renderCiSection(dashboard),
    MEASURED_RENDERING: renderRenderingSection(dashboard),
    FULL_TEST262_RUN: renderFullTest262Section(dashboard),
    JAVASCRIPT_CALL_OPTIMIZATION: renderSubsetTest262Section(dashboard),
    WEB_PLATFORM_CONFORMANCE: renderWebPlatformSection(dashboard),
    LIVE_SITE_RENDERING_BREADTH: renderLiveSiteSection(dashboard),
    INTERACTIVE_SHELL_AND_PERF: renderPerfSection(dashboard),
    BENCHMARKS_AND_PAGE_LOAD: renderBenchmarksSection(dashboard),
    REGRESSIONS: renderRegressions(dashboard),
    FAILURE_QUEUE: renderFailureQueue(dashboard),
    UNMEASURED_GATES: renderUnmeasuredGates(dashboard),
  };
  let output = template;
  for (const token of REQUIRED_TEMPLATE_TOKENS) {
    if (!template.includes(`{{${token}}}`)) {
      throw new Error(`status template is missing token {{${token}}}`);
    }
    output = output.replaceAll(`{{${token}}}`, sections[token]);
  }
  const unresolved = /\{\{[A-Z0-9_]+\}\}/u.exec(output);
  if (unresolved !== null) {
    throw new Error(`status template has unresolved token ${unresolved[0]}`);
  }
  return output.endsWith("\n") ? output : `${output}\n`;
}
