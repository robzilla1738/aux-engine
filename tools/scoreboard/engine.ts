// Deterministic scoreboard aggregation, regression marking, and failure ranking.
//
// Spec: Aux Engine SPEC §1 (North-Star Targets), §23 (Performance, Memory, and
// Energy Engineering), §24 (Testing, Differential Oracles, and Fuzzing), and
// §29 (ratchet-only CI). Receipts are never fabricated: a gate without a receipt
// is unmeasured, and a receipt with a missing or mismatched engine SHA stays
// explicit rather than being presented as current-tip verified.

import {
  SCOREBOARD_SCHEMA,
  STATUS_TIP_NOTE,
  type ConformanceCounts,
  type DataPoint,
  type FailureCandidate,
  type GateCategory,
  type GateCounts,
  type GateResult,
  type GateStatus,
  type LoadedInputs,
  type MetricRow,
  type RankedFailure,
  type ReceiptObservation,
  type ReceiptSummary,
  type RegressionEntry,
  type ScoreboardDashboard,
  type ScoreboardMetrics,
  type ScoreboardSummary,
  type TipMatch,
  type TipSummary,
  type VerificationState,
} from "./model.ts";
import { isBaselineEvidencePath } from "./receipts.ts";

export interface BuildOptions {
  loaded: LoadedInputs;
  tipSha: string;
  tipSource: string;
  baselineRef: string;
}

interface StaticGate {
  id: string;
  title: string;
  category: GateCategory;
  required: boolean;
  aggregateIds: string[];
}

const TEST262_FULL_TIERS = [
  "tier0-interpreter",
  "tier1-baseline-jit",
  "tier2-fast-optimizing-jit",
  "tier3-peak-optimizing-compiler",
];

const STATIC_GATES: StaticGate[] = [
  {
    id: "ci/macos-arm64",
    title: "cargo xtask verify (macOS arm64)",
    category: "ci",
    required: true,
    aggregateIds: [],
  },
  {
    id: "ci/linux-x86_64",
    title: "cargo xtask verify (Linux x86-64)",
    category: "ci",
    required: true,
    aggregateIds: [],
  },
  {
    id: "ci/linux-arm64",
    title: "cargo xtask verify (Linux arm64)",
    category: "ci",
    required: true,
    aggregateIds: [],
  },
  {
    id: "wpt/full-corpus",
    title: "Full WPT corpus (all standard directories, wptserve + testdriver)",
    category: "conformance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "test262/full/tier0-interpreter",
    title: "Full Test262 tier0-interpreter",
    category: "conformance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "test262/full/tier1-baseline-jit",
    title: "Full Test262 tier1-baseline-jit",
    category: "conformance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "test262/full/tier2-fast-optimizing-jit",
    title: "Full Test262 tier2-fast-optimizing-jit",
    category: "conformance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "test262/full/tier3-peak-optimizing-compiler",
    title: "Full Test262 tier3-peak-optimizing-compiler",
    category: "conformance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "test262/full/all-tiers",
    title: "Full Test262 across all four JS tiers",
    category: "conformance",
    required: true,
    aggregateIds: TEST262_FULL_TIERS.map((tier) => `test262/full/${tier}`),
  },
  {
    id: "perf/speedometer",
    title: "Speedometer 3.x vs Chrome (pinned lab)",
    category: "performance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "perf/jetstream",
    title: "JetStream 3 vs Chrome (pinned lab)",
    category: "performance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "perf/motionmark",
    title: "MotionMark 1.3 vs Chrome (pinned lab)",
    category: "performance",
    required: true,
    aggregateIds: [],
  },
  {
    id: "corpus/sites-10000",
    title: "10,000-site corpus",
    category: "corpus",
    required: true,
    aggregateIds: [],
  },
  {
    id: "journeys/apps-300",
    title: "300-app journeys",
    category: "corpus",
    required: true,
    aggregateIds: [],
  },
  {
    id: "security/unsafe-ledger",
    title: "Unsafe ledger ratchet",
    category: "security",
    required: true,
    aggregateIds: [],
  },
];

function isPreferredObservation(a: ReceiptObservation, b: ReceiptObservation, tipSha: string): boolean {
  if (a.isMoonshotReceipt !== b.isMoonshotReceipt) return a.isMoonshotReceipt;
  const aMatch = a.engineSha.length > 0 && a.engineSha === tipSha;
  const bMatch = b.engineSha.length > 0 && b.engineSha === tipSha;
  if (aMatch !== bMatch) return aMatch;
  if (a.recordedAt.length > 0 || b.recordedAt.length > 0) {
    if (a.recordedAt !== b.recordedAt) {
      if (a.recordedAt.length === 0) return false;
      if (b.recordedAt.length === 0) return true;
      return a.recordedAt > b.recordedAt;
    }
  }
  if (!a.isMoonshotReceipt && !b.isMoonshotReceipt) {
    if (a.counts !== null && b.counts !== null) {
      if (a.counts.passed !== b.counts.passed) return a.counts.passed > b.counts.passed;
      if (a.counts.total !== b.counts.total) return a.counts.total > b.counts.total;
    }
    const aBase = isBaselineEvidencePath(a.path);
    const bBase = isBaselineEvidencePath(b.path);
    if (aBase !== bBase) return aBase;
    const aVersion = lastNumericToken(a.path);
    const bVersion = lastNumericToken(b.path);
    if (aVersion !== bVersion) return aVersion > bVersion;
  }
  return a.path.localeCompare(b.path) < 0;
}

function lastNumericToken(path: string): number {
  const name = path.split("/").pop() ?? path;
  const matches = name.match(/\d+/gu);
  if (matches === null || matches.length === 0) return 0;
  const last = matches[matches.length - 1];
  return last === undefined ? 0 : Number(last);
}

function choosePreferred(observations: ReceiptObservation[], tipSha: string): ReceiptObservation | null {
  if (observations.length === 0) return null;
  let best = observations[0];
  if (best === undefined) return null;
  for (const candidate of observations.slice(1)) {
    if (isPreferredObservation(candidate, best, tipSha)) best = candidate;
  }
  return best;
}

function tipMatchFor(observation: ReceiptObservation, tipSha: string): TipMatch {
  if (observation.engineSha.length === 0) return "missing";
  return observation.engineSha === tipSha ? "match" : "mismatch";
}

function verificationFor(tipMatch: TipMatch): VerificationState {
  if (tipMatch === "match") return "verified";
  if (tipMatch === "mismatch") return "mismatched";
  return "missing";
}

function gateFromObservation(
  observation: ReceiptObservation,
  tipSha: string,
  existing: StaticGate | undefined,
): GateResult {
  const tipMatch = tipMatchFor(observation, tipSha);
  return {
    id: observation.gateId,
    title: existing?.title ?? observation.title,
    category: existing?.category ?? observation.category,
    status: observation.status,
    required:
      existing?.required ??
      (observation.category === "ci" ||
        observation.category === "conformance" ||
        observation.category === "security" ||
        observation.category === "corpus"),
    tipMatch,
    verification: verificationFor(tipMatch),
    engineTipSha: tipSha,
    receiptEngineSha: observation.engineSha.length > 0 ? observation.engineSha : null,
    receiptPath: observation.path,
    receiptSha256: observation.sha256,
    recordedAt: observation.recordedAt.length > 0 ? observation.recordedAt : null,
    counts: observation.counts,
    numbers: observation.numbers,
    summary: observation.summary,
    checks: observation.checks,
    subgateIds: [],
  };
}

function unmeasuredGate(definition: StaticGate, tipSha: string): GateResult {
  return {
    id: definition.id,
    title: definition.title,
    category: definition.category,
    status: "unmeasured",
    required: definition.required,
    tipMatch: "unmeasured",
    verification: "missing",
    engineTipSha: tipSha,
    receiptEngineSha: null,
    receiptPath: null,
    receiptSha256: null,
    recordedAt: null,
    counts: null,
    numbers: [],
    summary: "not measured (no receipt)",
    checks: [],
    subgateIds: definition.aggregateIds,
  };
}

function aggregateStatus(subgates: GateResult[]): GateStatus {
  if (subgates.length === 0) return "unmeasured";
  if (subgates.every((gate) => gate.status === "unmeasured")) return "unmeasured";
  if (subgates.some((gate) => gate.status === "fail")) return "fail";
  if (subgates.some((gate) => gate.status === "unmeasured" || gate.status === "pending")) return "pending";
  return "pass";
}

function aggregateTipMatch(subgates: GateResult[]): TipMatch {
  if (subgates.length === 0) return "unmeasured";
  if (subgates.every((gate) => gate.tipMatch === "unmeasured")) return "unmeasured";
  if (subgates.some((gate) => gate.tipMatch === "mismatch")) return "mismatch";
  if (subgates.some((gate) => gate.tipMatch === "missing" || gate.tipMatch === "unmeasured")) {
    return "missing";
  }
  return "match";
}

function aggregateGate(definition: StaticGate, byId: Map<string, GateResult>, tipSha: string): GateResult {
  const subgates = definition.aggregateIds
    .map((id) => byId.get(id))
    .filter((gate): gate is GateResult => gate !== undefined);
  const status = aggregateStatus(subgates);
  const tipMatch = aggregateTipMatch(subgates);
  const parts = subgates.map((gate) => `${gate.id.split("/").pop() ?? gate.id}=${gate.status}`);
  const receiptPaths = subgates
    .map((gate) => gate.receiptPath)
    .filter((path): path is string => path !== null)
    .toSorted();
  const firstReceipt = subgates.find((gate) => gate.receiptPath !== null) ?? null;
  return {
    id: definition.id,
    title: definition.title,
    category: definition.category,
    status,
    required: definition.required,
    tipMatch,
    verification: verificationFor(tipMatch),
    engineTipSha: tipSha,
    receiptEngineSha: firstReceipt?.receiptEngineSha ?? null,
    receiptPath: receiptPaths.length > 0 ? receiptPaths.join(",") : null,
    receiptSha256: firstReceipt?.receiptSha256 ?? null,
    recordedAt: firstReceipt?.recordedAt ?? null,
    counts: null,
    numbers: [],
    summary: `${subgates.filter((gate) => gate.status !== "unmeasured").length}/${definition.aggregateIds.length} tiers have receipts: ${parts.join(", ")}`,
    checks: [],
    subgateIds: definition.aggregateIds,
  };
}

function unsafeLedgerGate(
  observations: ReceiptObservation[],
  tipSha: string,
  definition: StaticGate,
): GateResult {
  const candidates: Array<{ observation: ReceiptObservation; point: DataPoint }> = [];
  for (const observation of observations) {
    const point = observation.numbers.find((item) => item.id.endsWith(".unsafe_violations"));
    if (point !== undefined) candidates.push({ observation, point });
  }
  if (candidates.length === 0) return unmeasuredGate(definition, tipSha);
  let best = candidates[0];
  if (best === undefined) return unmeasuredGate(definition, tipSha);
  for (const candidate of candidates.slice(1)) {
    if (isPreferredObservation(candidate.observation, best.observation, tipSha)) best = candidate;
  }
  const status: GateStatus = best.point.value === 0 ? "pass" : "fail";
  const tipMatch = tipMatchFor(best.observation, tipSha);
  return {
    id: definition.id,
    title: definition.title,
    category: definition.category,
    status,
    required: definition.required,
    tipMatch,
    verification: verificationFor(tipMatch),
    engineTipSha: tipSha,
    receiptEngineSha: best.observation.engineSha.length > 0 ? best.observation.engineSha : null,
    receiptPath: best.observation.path,
    receiptSha256: best.observation.sha256,
    recordedAt: best.observation.recordedAt.length > 0 ? best.observation.recordedAt : null,
    counts: null,
    numbers: [best.point],
    summary: `${best.point.value} unsafe-ledger violations`,
    checks: [],
    subgateIds: [],
  };
}

function regressionEntry(
  gateId: string,
  kind: string,
  subject: string,
  detail: string,
  previous: string,
  current: string,
  baselinePath: string,
  currentPath: string,
): RegressionEntry {
  return {
    id: `${gateId}::${kind}::${subject}`,
    gateId,
    kind,
    subject,
    detail,
    previous,
    current,
    baselinePath,
    currentPath,
  };
}

function statusRank(status: string): number {
  if (status === "skip") return 0;
  if (status === "error") return 1;
  if (status === "fail") return 2;
  return 3;
}

function compareCounts(
  gateId: string,
  baseline: ConformanceCounts,
  current: ConformanceCounts,
  baselinePath: string,
  currentPath: string,
): RegressionEntry[] {
  const regressions: RegressionEntry[] = [];
  if (current.total < baseline.total) {
    regressions.push(
      regressionEntry(
        gateId,
        "denominator-shrunk",
        "total",
        `whole-corpus denominator decreased from ${baseline.total} to ${current.total}`,
        String(baseline.total),
        String(current.total),
        baselinePath,
        currentPath,
      ),
    );
  }
  if (current.passed < baseline.passed) {
    regressions.push(
      regressionEntry(
        gateId,
        "passed-decreased",
        "passed",
        `passed count decreased from ${baseline.passed} to ${current.passed}`,
        String(baseline.passed),
        String(current.passed),
        baselinePath,
        currentPath,
      ),
    );
  }
  if (current.failed > baseline.failed) {
    regressions.push(
      regressionEntry(
        gateId,
        "failed-increased",
        "failed",
        `failed count increased from ${baseline.failed} to ${current.failed}`,
        String(baseline.failed),
        String(current.failed),
        baselinePath,
        currentPath,
      ),
    );
  }
  if (current.errors > baseline.errors) {
    regressions.push(
      regressionEntry(
        gateId,
        "errors-increased",
        "errors",
        `error count increased from ${baseline.errors} to ${current.errors}`,
        String(baseline.errors),
        String(current.errors),
        baselinePath,
        currentPath,
      ),
    );
  }
  if (current.skipped > baseline.skipped) {
    regressions.push(
      regressionEntry(
        gateId,
        "skipped-increased",
        "skipped",
        `skipped/unsupported count increased from ${baseline.skipped} to ${current.skipped}`,
        String(baseline.skipped),
        String(current.skipped),
        baselinePath,
        currentPath,
      ),
    );
  }
  return regressions;
}

function compareReftests(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  const before = baseline.reftest;
  const after = current.reftest;
  if (before === null || after === null) return [];
  const regressions: RegressionEntry[] = [];
  if (before.policy !== after.policy) {
    regressions.push(
      regressionEntry(
        gateId,
        "policy-changed",
        "policy",
        `reftest comparison policy changed: ${before.policy} -> ${after.policy}`,
        before.policy,
        after.policy,
        baseline.path,
        current.path,
      ),
    );
  }
  if (before.viewport !== after.viewport) {
    regressions.push(
      regressionEntry(
        gateId,
        "viewport-changed",
        "viewport",
        `reftest viewport changed: ${before.viewport} -> ${after.viewport}`,
        before.viewport,
        after.viewport,
        baseline.path,
        current.path,
      ),
    );
  }
  const beforeCases = new Map(before.cases.map((row) => [row.name, row]));
  const afterCases = new Map(after.cases.map((row) => [row.name, row]));
  const names = [...new Set([...beforeCases.keys(), ...afterCases.keys()])].toSorted();
  for (const name of names) {
    const old = beforeCases.get(name);
    const next = afterCases.get(name);
    if (old === undefined) {
      if (next !== undefined && next.status !== "pass") {
        regressions.push(
          regressionEntry(
            gateId,
            "new-failure",
            name,
            `new reftest case is ${next.status}`,
            "absent",
            next.status,
            baseline.path,
            current.path,
          ),
        );
      }
      continue;
    }
    if (next === undefined) {
      regressions.push(
        regressionEntry(
          gateId,
          "missing-case",
          name,
          `reftest case disappeared from the run`,
          old.status,
          "missing",
          baseline.path,
          current.path,
        ),
      );
      continue;
    }
    if (statusRank(next.status) < statusRank(old.status)) {
      regressions.push(
        regressionEntry(
          gateId,
          "status-regressed",
          name,
          `reftest status regressed: ${old.status} -> ${next.status}`,
          old.status,
          next.status,
          baseline.path,
          current.path,
        ),
      );
    }
    if (old.status === "pass" && next.status === "pass" &&
        old.actualNonBackgroundPixels + old.expectedNonBackgroundPixels > 0 &&
        next.actualNonBackgroundPixels + next.expectedNonBackgroundPixels === 0) {
      regressions.push(
        regressionEntry(
          gateId,
          "visible-pass-became-blank",
          name,
          `visible passing reftest became blank on both sides`,
          `${old.actualNonBackgroundPixels}/${old.expectedNonBackgroundPixels}px`,
          "0/0px",
          baseline.path,
          current.path,
        ),
      );
    }
    if (next.threshold > old.threshold) {
      regressions.push(
        regressionEntry(
          gateId,
          "tolerance-widened",
          `${name}.threshold`,
          `reftest threshold increased: ${old.threshold} -> ${next.threshold}`,
          String(old.threshold),
          String(next.threshold),
          baseline.path,
          current.path,
        ),
      );
    }
    if (next.pixelBudget > old.pixelBudget) {
      regressions.push(
        regressionEntry(
          gateId,
          "budget-widened",
          `${name}.pixel_budget`,
          `reftest pixel budget increased: ${old.pixelBudget} -> ${next.pixelBudget}`,
          String(old.pixelBudget),
          String(next.pixelBudget),
          baseline.path,
          current.path,
        ),
      );
    }
    if (next.actualScriptsExecuted < old.actualScriptsExecuted) {
      regressions.push(
        regressionEntry(
          gateId,
          "scripts-decreased",
          `${name}.actual_scripts_executed`,
          `executed scripts decreased: ${old.actualScriptsExecuted} -> ${next.actualScriptsExecuted}`,
          String(old.actualScriptsExecuted),
          String(next.actualScriptsExecuted),
          baseline.path,
          current.path,
        ),
      );
    }
    if (next.actualScriptErrors > old.actualScriptErrors) {
      regressions.push(
        regressionEntry(
          gateId,
          "script-errors-increased",
          `${name}.actual_script_errors`,
          `script errors increased: ${old.actualScriptErrors} -> ${next.actualScriptErrors}`,
          String(old.actualScriptErrors),
          String(next.actualScriptErrors),
          baseline.path,
          current.path,
        ),
      );
    }
    if (next.actualUnsupportedSvgElements > old.actualUnsupportedSvgElements) {
      regressions.push(
        regressionEntry(
          gateId,
          "unsupported-svg-increased",
          `${name}.actual_unsupported_svg_elements`,
          `unsupported SVG elements increased: ${old.actualUnsupportedSvgElements} -> ${next.actualUnsupportedSvgElements}`,
          String(old.actualUnsupportedSvgElements),
          String(next.actualUnsupportedSvgElements),
          baseline.path,
          current.path,
        ),
      );
    }
    if (old.status === next.status && (old.status === "pass" || old.status === "fail")) {
      if (next.differingPixels > old.differingPixels) {
        regressions.push(
          regressionEntry(
            gateId,
            "differing-pixels-increased",
            `${name}.differing_pixels`,
            `differing pixels increased: ${old.differingPixels} -> ${next.differingPixels}`,
            String(old.differingPixels),
            String(next.differingPixels),
            baseline.path,
            current.path,
          ),
        );
      }
      if (next.maxChannelDelta > old.maxChannelDelta) {
        regressions.push(
          regressionEntry(
            gateId,
            "channel-delta-increased",
            `${name}.max_channel_delta`,
            `max channel delta increased: ${old.maxChannelDelta} -> ${next.maxChannelDelta}`,
            String(old.maxChannelDelta),
            String(next.maxChannelDelta),
            baseline.path,
            current.path,
          ),
        );
      }
      if (old.actualSize === old.expectedSize && next.actualSize !== next.expectedSize) {
        regressions.push(
          regressionEntry(
            gateId,
            "size-mismatch",
            `${name}.actual_size`,
            `new reftest size mismatch: actual ${next.actualSize} vs expected ${next.expectedSize}`,
            old.actualSize,
            next.actualSize,
            baseline.path,
            current.path,
          ),
        );
      }
    }
  }
  return regressions;
}

function passedTest262State(tier: string, state: string): boolean {
  if (tier === "tier0-interpreter") return state === "interpreted";
  return state === "emitted" || state === "osr";
}

function compareTest262(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  const before = baseline.test262;
  const after = current.test262;
  if (before === null || after === null) return [];
  if (before.tier !== after.tier) return [];
  if (baseline.sha256 === current.sha256) return [];
  const regressions: RegressionEntry[] = [];
  for (const name of [...before.caseStates.keys()].toSorted()) {
    const oldState = before.caseStates.get(name);
    const nextState = after.caseStates.get(name);
    if (oldState === undefined) continue;
    if (!passedTest262State(before.tier, oldState)) continue;
    if (nextState === undefined) {
      regressions.push(
        regressionEntry(
          gateId,
          "missing-case",
          name,
          `Test262 case missing from current receipt`,
          oldState,
          "missing",
          baseline.path,
          current.path,
        ),
      );
    } else if (!passedTest262State(after.tier, nextState)) {
      regressions.push(
        regressionEntry(
          gateId,
          "native-pass-lost",
          name,
          `Test262 passing case regressed on ${before.tier}: ${oldState} -> ${nextState}`,
          oldState,
          nextState,
          baseline.path,
          current.path,
        ),
      );
    }
  }
  return regressions;
}

function compareSubtests(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  const before = baseline.subtests;
  const after = current.subtests;
  if (before === null || after === null) return [];
  if (baseline.sha256 === current.sha256) return [];
  const regressions: RegressionEntry[] = [];
  for (const key of [...before.cases.keys()].toSorted()) {
    const old = before.cases.get(key);
    const next = after.cases.get(key);
    if (old === undefined) continue;
    if (old.status !== "PASS") continue;
    if (next === undefined || next.status !== "PASS") {
      regressions.push(
        regressionEntry(
          gateId,
          "subtest-pass-lost",
          key,
          `WPT subtest regressed: PASS -> ${next?.status ?? "missing"}`,
          "PASS",
          next?.status ?? "missing",
          baseline.path,
          current.path,
        ),
      );
    }
  }
  return regressions;
}

function formatValue(value: number): string {
  if (Number.isInteger(value)) return String(value);
  return String(Number(value.toFixed(4)));
}

function compareNumbers(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  const beforeMap = new Map(baseline.numbers.map((point) => [point.id, point]));
  const regressions: RegressionEntry[] = [];
  for (const point of current.numbers) {
    const old = beforeMap.get(point.id);
    if (old === undefined || old.direction !== point.direction || point.direction === "informational") {
      continue;
    }
    const regressed =
      point.direction === "higher-is-better" ? point.value < old.value : point.value > old.value;
    if (regressed) {
      regressions.push(
        regressionEntry(
          gateId,
          "metric-regressed",
          point.id,
          `${point.label} regressed: ${formatValue(old.value)}${point.unit.length > 0 ? ` ${point.unit}` : ""} -> ${formatValue(point.value)}${point.unit.length > 0 ? ` ${point.unit}` : ""}`,
          formatValue(old.value),
          formatValue(point.value),
          baseline.path,
          current.path,
        ),
      );
    }
  }
  return regressions;
}

function compareChecks(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  const beforeMap = new Map(baseline.checks.map((check) => [check.id, check]));
  const regressions: RegressionEntry[] = [];
  for (const check of current.checks) {
    const old = beforeMap.get(check.id);
    if (old === undefined) continue;
    if (old.status === "pass" && check.status !== "pass") {
      regressions.push(
        regressionEntry(
          gateId,
          "check-regressed",
          check.id,
          `check ${check.id} regressed: ${old.status} -> ${check.status}`,
          old.status,
          check.status,
          baseline.path,
          current.path,
        ),
      );
    }
  }
  return regressions;
}

function compareObservations(
  gateId: string,
  baseline: ReceiptObservation,
  current: ReceiptObservation,
): RegressionEntry[] {
  if (baseline.path === current.path && baseline.sha256 === current.sha256) return [];
  const regressions: RegressionEntry[] = [];
  if (baseline.counts !== null && current.counts !== null) {
    regressions.push(
      ...compareCounts(gateId, baseline.counts, current.counts, baseline.path, current.path),
    );
  }
  regressions.push(
    ...compareReftests(gateId, baseline, current),
    ...compareTest262(gateId, baseline, current),
    ...compareSubtests(gateId, baseline, current),
    ...compareNumbers(gateId, baseline, current),
    ...compareChecks(gateId, baseline, current),
  );
  return regressions;
}

function buildMetrics(gates: GateResult[]): ScoreboardMetrics {
  const metrics: ScoreboardMetrics = {
    conformance: [],
    benchmarks: [],
    pageLoad: [],
    performance: [],
    ci: [],
  };
  const seen = new Set<string>();
  for (const gate of gates) {
    if (gate.receiptPath === null || gate.status === "unmeasured") continue;
    if (gate.subgateIds.length > 0 && gate.receiptPath.includes(",")) continue;
    for (const number of gate.numbers) {
      const key = number.id;
      if (seen.has(key)) continue;
      seen.add(key);
      const row: MetricRow = {
        id: number.id,
        label: number.label,
        value: number.value,
        unit: number.unit,
        direction: number.direction,
        section: number.section,
        gateId: gate.id,
        receiptPath: gate.receiptPath,
        engineSha: gate.receiptEngineSha ?? "",
        status: gate.status,
      };
      metrics[number.section].push(row);
    }
  }
  for (const section of [
    "conformance",
    "benchmarks",
    "pageLoad",
    "performance",
    "ci",
  ] as const) {
    metrics[section].sort((a, b) => a.id.localeCompare(b.id));
  }
  return metrics;
}

function summarizeReceipts(observations: ReceiptObservation[]): ReceiptSummary[] {
  const sorted = observations.toSorted((a, b) =>
    a.path === b.path ? a.gateId.localeCompare(b.gateId) : a.path.localeCompare(b.path),
  );
  return sorted.map((observation) => ({
    path: observation.path,
    sha256: observation.sha256,
    kind: observation.kind,
    schema: observation.schema,
    gateId: observation.gateId,
    engineSha: observation.engineSha,
    recordedAt: observation.recordedAt,
    status: observation.status,
    baselinePath: observation.baselinePath,
  }));
}

function rankFailures(
  selectedByGate: Map<string, ReceiptObservation>,
): RankedFailure[] {
  const byId = new Map<string, FailureCandidate & { gateId: string }>();
  for (const gateId of [...selectedByGate.keys()].toSorted()) {
    const observation = selectedByGate.get(gateId);
    if (observation === undefined) continue;
    for (const failure of observation.failures) {
      const id = `${gateId}::${failure.id}`;
      const existing = byId.get(id);
      if (existing === undefined) {
        byId.set(id, { ...failure, id, gateId });
      } else if (
        failure.testsBlocked > existing.testsBlocked ||
        (failure.testsBlocked === existing.testsBlocked && failure.sitesBlocked > existing.sitesBlocked)
      ) {
        byId.set(id, { ...failure, id, gateId });
      }
    }
  }
  const sorted = [...byId.values()].toSorted((a, b) => {
    if (a.testsBlocked !== b.testsBlocked) return b.testsBlocked - a.testsBlocked;
    if (a.sitesBlocked !== b.sitesBlocked) return b.sitesBlocked - a.sitesBlocked;
    return a.id.localeCompare(b.id);
  });
  return sorted.map((failure, index): RankedFailure => ({
    id: failure.id,
    detail: failure.detail,
    testsBlocked: failure.testsBlocked,
    sitesBlocked: failure.sitesBlocked,
    priority: failure.priority,
    owner: failure.owner,
    gateId: failure.gateId,
    rank: index + 1,
  }));
}

export function buildScoreboard(options: BuildOptions): ScoreboardDashboard {
  const { loaded, tipSha, tipSource, baselineRef } = options;
  const byGate = new Map<string, ReceiptObservation[]>();
  for (const observation of loaded.observations) {
    const list = byGate.get(observation.gateId) ?? [];
    list.push(observation);
    byGate.set(observation.gateId, list);
  }
  const baselineByGate = new Map<string, ReceiptObservation[]>();
  for (const observation of loaded.baselineObservations) {
    const list = baselineByGate.get(observation.gateId) ?? [];
    list.push(observation);
    baselineByGate.set(observation.gateId, list);
  }
  const staticById = new Map(STATIC_GATES.map((definition) => [definition.id, definition]));
  const gateIds = [...new Set([...staticById.keys(), ...byGate.keys()])].toSorted();
  const gateById = new Map<string, GateResult>();
  const selectedByGate = new Map<string, ReceiptObservation>();
  const aggregateIds = new Set(
    STATIC_GATES.filter((definition) => definition.aggregateIds.length > 0).map((definition) => definition.id),
  );

  for (const gateId of gateIds) {
    const observations = byGate.get(gateId) ?? [];
    const selected = choosePreferred(observations, tipSha);
    const definition = staticById.get(gateId);
    if (selected === null) {
      if (definition !== undefined) {
        if (definition.id === "security/unsafe-ledger") {
          gateById.set(gateId, unsafeLedgerGate(loaded.observations, tipSha, definition));
        } else {
          gateById.set(gateId, unmeasuredGate(definition, tipSha));
        }
      }
      continue;
    }
    if (definition !== undefined && definition.id === "security/unsafe-ledger" && !selected.isMoonshotReceipt) {
      const derived = unsafeLedgerGate(observations, tipSha, definition);
      gateById.set(gateId, derived);
      const obs = choosePreferred(
        observations.filter((item) => item.numbers.some((point) => point.id.endsWith(".unsafe_violations"))),
        tipSha,
      );
      if (obs !== null) selectedByGate.set(gateId, obs);
      continue;
    }
    if (definition !== undefined && aggregateIds.has(definition.id) && selected.isMoonshotReceipt) {
      const result = gateFromObservation(selected, tipSha, definition);
      result.subgateIds = definition.aggregateIds;
      gateById.set(gateId, result);
      selectedByGate.set(gateId, selected);
      continue;
    }
    if (definition !== undefined && aggregateIds.has(definition.id)) {
      gateById.set(gateId, aggregateGate(definition, gateById, tipSha));
      continue;
    }
    gateById.set(gateId, gateFromObservation(selected, tipSha, definition));
    selectedByGate.set(gateId, selected);
  }
  for (const definition of STATIC_GATES) {
    if (!aggregateIds.has(definition.id)) continue;
    if (definition.id === "security/unsafe-ledger") continue;
    const existing = gateById.get(definition.id);
    if (existing !== undefined && existing.status !== "unmeasured" && existing.subgateIds.length > 0 && existing.receiptPath !== null && !existing.receiptPath.includes(",")) {
      continue;
    }
    gateById.set(definition.id, aggregateGate(definition, gateById, tipSha));
  }
  const gates = [...gateById.values()].toSorted((a, b) => a.id.localeCompare(b.id));

  const regressionsById = new Map<string, RegressionEntry>();
  for (const gate of gates) {
    const current = selectedByGate.get(gate.id);
    if (current === undefined) continue;
    let baselineCandidates: ReceiptObservation[] = [];
    if (current.baselinePath.length > 0) {
      const explicit = loaded.baselineObservations.filter((item) => item.path === current.baselinePath);
      baselineCandidates = explicit.filter((item) => item.gateId === current.gateId);
      if (baselineCandidates.length === 0) baselineCandidates = explicit;
    } else {
      baselineCandidates = baselineByGate.get(gate.id) ?? [];
    }
    const baseline = choosePreferred(baselineCandidates, tipSha) ?? baselineCandidates[0] ?? null;
    if (baseline === null) continue;
    for (const regression of compareObservations(gate.id, baseline, current)) {
      regressionsById.set(regression.id, regression);
    }
  }
  const regressions = [...regressionsById.values()].toSorted((a, b) => a.id.localeCompare(b.id));

  const failureQueue = rankFailures(selectedByGate);
  const metrics = buildMetrics(gates);
  const gateCounts: GateCounts = { pass: 0, fail: 0, pending: 0, unmeasured: 0 };
  const tipSummary: TipSummary = { match: 0, mismatch: 0, missing: 0, unmeasured: 0 };
  for (const gate of gates) {
    gateCounts[gate.status]++;
    tipSummary[gate.tipMatch]++;
  }
  const summary: ScoreboardSummary = {
    gateCounts,
    tipSummary,
    regressionCount: regressions.length,
    failureCount: failureQueue.length,
    receiptCount: loaded.observations.length,
    parseErrorCount: loaded.parseErrors.length,
  };
  return {
    schema: SCOREBOARD_SCHEMA,
    generator: "aux-engine/tools/scoreboard",
    generatorVersion: 1,
    engineTipSha: tipSha,
    engineTipSource: tipSource,
    baselineRef,
    summary,
    gates,
    regressions,
    failureQueue,
    metrics,
    receipts: summarizeReceipts(loaded.observations),
    parseErrors: loaded.parseErrors.toSorted(),
  };
}

export { STATUS_TIP_NOTE };
