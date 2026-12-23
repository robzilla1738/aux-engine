// Evidence receipt discovery and normalization for the Moonshot 05 scoreboard.
//
// Every recognized receipt is reduced to an observation with a gate id, a
// verdict, provenance (path, SHA-256, optional engine SHA), normalized counts,
// typed numbers, and per-failure entries. Existing evidence formats and the
// Moonshot 05 receipt schema are both accepted. Unrecognized JSON is ignored;
// malformed recognized receipts are reported as parse errors instead of being
// silently dropped.

import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";

import {
  asArray,
  asNumber,
  asObject,
  asString,
  optionalBoolean,
  optionalNumber,
  optionalString,
  parseJsonValue,
  tagOf,
  type JsonObject,
  type JsonValue,
} from "../compat/json-schema.ts";
import { parseReceiptV2 } from "../evidence/receipt.ts";
import {
  RECEIPT_SCHEMA,
  RECEIPT_V2_SCHEMA,
  VERIFY_RECEIPT_SCHEMA,
  isGateCategory,
  isGateStatus,
  isMetricDirection,
  isMetricSection,
  type ConformanceCounts,
  type DataPoint,
  type FailureCandidate,
  type GateCategory,
  type GateStatus,
  type LoadOptions,
  type LoadedInputs,
  type ObservationKind,
  type ReceiptCheck,
  type ReceiptObservation,
  type ReftestCase,
  type ReftestReceiptData,
  type SubtestCaseState,
  type SubtestReceiptData,
  type Test262ReceiptData,
} from "./model.ts";

const COMMIT_PATTERN = /^[0-9a-f]{40}$/;
const VERIFY_LOG_PATTERN = /^verify.*\.log$/;

function sha256Text(text: string): string {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function requireInt(obj: JsonObject, key: string, context: string): number {
  const value = asNumber(obj[key], `${context}.${key}`);
  if (!Number.isInteger(value) || value < 0) {
    throw new Error(`${context}.${key}: expected a non-negative integer`);
  }
  return value;
}

function optionalInt(obj: JsonObject, key: string, fallback: number, context: string): number {
  if (obj[key] === undefined || obj[key] === null) return fallback;
  return requireInt(obj, key, context);
}

function requireObject(obj: JsonObject, key: string, context: string): JsonObject {
  const value = obj[key];
  if (value === undefined) throw new Error(`${context}: missing field '${key}'`);
  return asObject(value, `${context}.${key}`);
}

function optionalArray(obj: JsonObject, key: string, context: string): JsonValue[] {
  const value = obj[key];
  if (value === undefined || value === null) return [];
  return asArray(value, `${context}.${key}`);
}

function optionalStringValue(obj: JsonObject, key: string): string {
  const value = obj[key];
  if (value === undefined || value === null) return "";
  return asString(value, key);
}

function optionalSha(obj: JsonObject, key: string, context: string): string {
  const value = optionalStringValue(obj, key);
  if (value.length === 0) return "";
  if (!COMMIT_PATTERN.test(value)) {
    throw new Error(`${context}.${key}: expected a 40-character lowercase commit SHA`);
  }
  return value;
}

function sortedJson(value: JsonValue): JsonValue {
  if (value === null) return null;
  const tag = tagOf(value);
  if (tag === "[object Boolean]" || tag === "[object String]" || tag === "[object Number]") {
    return value;
  }
  if (Array.isArray(value)) return value.map(sortedJson);
  const obj = asObject(value, "stable-json");
  const result: JsonObject = {};
  for (const key of Object.keys(obj).toSorted()) {
    const child = obj[key];
    if (child !== undefined) result[key] = sortedJson(child);
  }
  return result;
}

function stableJson(value: JsonValue): string {
  return JSON.stringify(sortedJson(value));
}

function normalizeTestPath(raw: string): string {
  let path = raw.replaceAll("\\", "/");
  const markers = ["/.corpora/wpt/", ".corpora/wpt/", "/wpt/"];
  for (const marker of markers) {
    const index = path.indexOf(marker);
    if (index >= 0) {
      path = path.slice(index + marker.length);
      break;
    }
  }
  path = path.replace(/^\.\//u, "");
  const segments = path.split("/").filter((segment) => segment.length > 0);
  return segments.join("/");
}

function stem(path: string): string {
  const name = path.split("/").pop() ?? path;
  return name.replace(/\.json$/u, "").replace(/\.log$/u, "");
}



export function isBaselineEvidencePath(path: string): boolean {
  return (
    /^evidence\/reftests\/[^/]+\.json$/u.test(path) ||
    /^evidence\/test262-full-[^/]+\.json$/u.test(path) ||
    path === "evidence/wpt-idlharness-html-dom.json" ||
    path === "evidence/wpt-idlharness-dom.json" ||
    path === "evidence/compat-lab/baseline-100-clean-2026-12-15.json" ||
    path === "evidence/perf-lab-local-baseline.json"
  );
}

export function isAncestorCleanForPaths(
  repoRoot: string,
  engineSha: string,
  tipSha: string,
  inputPaths: string[],
): boolean {
  if (repoRoot.length === 0 || inputPaths.length === 0) return false;
  if (!COMMIT_PATTERN.test(engineSha) || !COMMIT_PATTERN.test(tipSha)) return false;
  const ancestor = spawnSync("git", ["-C", repoRoot, "merge-base", "--is-ancestor", engineSha, tipSha], {
    stdio: "ignore",
  });
  if (ancestor.status !== 0) return false;
  const diff = spawnSync("git", ["-C", repoRoot, "diff", "--quiet", engineSha, tipSha, "--", ...inputPaths], {
    stdio: "ignore",
  });
  return diff.status === 0;
}

function baseObservation(
  path: string,
  sha256: string,
  kind: ObservationKind,
  schema: string,
  gateId: string,
  title: string,
  category: GateCategory,
  status: GateStatus,
  engineSha: string,
  recordedAt: string,
): ReceiptObservation {
  return {
    path,
    sha256,
    kind,
    schema,
    gateId,
    title,
    category,
    status,
    engineSha,
    recordedAt,
    summary: "",
    counts: null,
    numbers: [],
    failures: [],
    checks: [],
    reftest: null,
    test262: null,
    subtests: null,
    baselinePath: "",
    isMoonshotReceipt: schema === RECEIPT_SCHEMA,
    isReceiptV2: schema === RECEIPT_V2_SCHEMA,
    stale: schema !== RECEIPT_V2_SCHEMA,
    reconciliationErrors: [],
    executed: null,
    selectionKind: null,
    aaInconclusive: false,
    estimateInconclusive: false,
    explicitUnrun: false,
  };
}

function computedCountStatus(counts: ConformanceCounts): GateStatus {
  if (counts.failed > 0 || counts.errors > 0) return "fail";
  if (counts.total === 0 || counts.unrun === counts.total) return "unrun";
  if (counts.skipped > 0 || counts.unrun > 0 || counts.manual > 0) return "inconclusive";
  return "pass";
}

function countSummary(counts: ConformanceCounts): string {
  const parts = [`${counts.passed}/${counts.total} passed`];
  if (counts.failed > 0) parts.push(`${counts.failed} failed`);
  if (counts.errors > 0) parts.push(`${counts.errors} errors`);
  if (counts.skipped > 0) parts.push(`${counts.skipped} skipped`);
  if (counts.unrun > 0) parts.push(`${counts.unrun} unrun`);
  if (counts.manual > 0) parts.push(`${counts.manual} manual`);
  return parts.join(", ");
}

function reconcileReftestCounts(
  cases: ReftestCase[],
  counts: ConformanceCounts,
): string[] {
  const errors: string[] = [];
  if (cases.length !== counts.total) {
    errors.push(`reftest case count (${cases.length}) != summary total (${counts.total})`);
  }
  let passCount = 0;
  let failCount = 0;
  let errorCount = 0;
  let skipCount = 0;
  for (const row of cases) {
    if (row.status === "pass") passCount++;
    else if (row.status === "fail") failCount++;
    else if (row.status === "error") errorCount++;
    else if (row.status === "skip") skipCount++;
  }
  if (passCount !== counts.passed) errors.push(`reftest case pass (${passCount}) != summary passed (${counts.passed})`);
  if (failCount !== counts.failed) errors.push(`reftest case fail (${failCount}) != summary failed (${counts.failed})`);
  if (errorCount !== counts.errors) errors.push(`reftest case error (${errorCount}) != summary errors (${counts.errors})`);
  if (skipCount !== counts.skipped) errors.push(`reftest case skip (${skipCount}) != summary skipped (${counts.skipped})`);
  return errors;
}

function reconcileTest262Tier(
  tier: string,
  summary: JsonObject,
  states: Map<string, string>,
  diagnosticSamples: JsonValue | undefined,
  context: string,
): string[] {
  const errors: string[] = [];
  const passed = requireInt(summary, "passed", context);
  const total = requireInt(summary, "total", context);
  const hasExplicitFailed = summary["failed"] !== undefined && summary["failed"] !== null;
  const failed = hasExplicitFailed ? requireInt(summary, "failed", context) : Math.max(0, total - passed);
  const deoptimized = optionalInt(summary, "deoptimized", 0, context);
  const unavailable = optionalInt(summary, "unavailable", 0, context);
  const harnessErrors = optionalInt(summary, "harness_errors", 0, context);

  const crCounts = new Map<string, number>();
  for (const state of states.values()) {
    crCounts.set(state, (crCounts.get(state) ?? 0) + 1);
  }
  const crTotal = states.size;
  if (crTotal !== total) {
    errors.push(`case_results count (${crTotal}) != summary.total (${total})`);
  }
  const crPassed =
    (crCounts.get("interpreted") ?? 0) +
    (crCounts.get("emitted") ?? 0) +
    (crCounts.get("osr") ?? 0);
  if (crPassed !== passed) {
    errors.push(`summary.passed (${passed}) != passing case_results count (${crPassed})`);
  }
  if (passed + failed > total) {
    errors.push(`summary.passed (${passed}) + summary.failed (${failed}) > summary.total (${total})`);
  }
  for (const field of ["interpreted", "deoptimized", "unavailable", "failed"] as const) {
    if (summary[field] === undefined || summary[field] === null) continue;
    const expected = requireInt(summary, field, context);
    const actual = crCounts.get(field) ?? 0;
    if (expected !== actual) {
      errors.push(`summary.${field} (${expected}) != case_results ${field} (${actual})`);
    }
  }
  for (const field of ["emitted", "osr"] as const) {
    if (summary[field] === undefined || summary[field] === null) continue;
    const expected = requireInt(summary, field, context);
    const actual = crCounts.get(field) ?? 0;
    if (actual > expected) {
      errors.push(`case_results ${field} (${actual}) > summary.${field} (${expected})`);
    }
  }
  if (summary["emitted_passed"] !== undefined && summary["emitted_passed"] !== null) {
    const expected = requireInt(summary, "emitted_passed", context);
    const actual = crCounts.get("emitted") ?? 0;
    if (expected !== actual) {
      errors.push(`summary.emitted_passed (${expected}) != case_results emitted (${actual})`);
    }
  }
  if (hasExplicitFailed) {
    const partitionSum = passed + failed + deoptimized + unavailable + harnessErrors;
    if (partitionSum !== total) {
      errors.push(
        `summary partition passed+failed+deoptimized+unavailable+harness_errors (${partitionSum}) != total (${total})`,
      );
    }
  }

  if (diagnosticSamples !== undefined && diagnosticSamples !== null && tagOf(diagnosticSamples) === "[object Object]") {
    const dsObj = asObject(diagnosticSamples, `${context}.diagnostic_samples`);
    const tierSamplesRaw = dsObj[tier];
    if (tierSamplesRaw !== undefined && tierSamplesRaw !== null && tagOf(tierSamplesRaw) === "[object Array]") {
      const tierSamples = asArray(tierSamplesRaw, `${context}.diagnostic_samples.${tier}`);
      let suffixIndex: Map<string, string[]> | null = null;
      let completionCount = 0;
      let contradictoryCount = 0;
      for (const rawItem of tierSamples) {
        if (tagOf(rawItem) !== "[object Object]") continue;
        const item = asObject(rawItem, `${context}.diagnostic_samples.${tier}[]`);
        if (optionalString(item, "kind", "") !== "completion") continue;
        completionCount++;
        const testId = optionalString(item, "test_id", "");
        if (testId.length === 0) continue;
        let matched: string[];
        const exact = states.get(testId);
        if (exact !== undefined) {
          matched = [exact];
        } else {
          if (suffixIndex === null) {
            suffixIndex = new Map<string, string[]>();
            for (const [key, state] of states.entries()) {
              const pipeIdx = key.indexOf("|");
              if (pipeIdx < 0) continue;
              const suffix = key.slice(pipeIdx + 1);
              const existing = suffixIndex.get(suffix) ?? [];
              existing.push(state);
              suffixIndex.set(suffix, existing);
            }
          }
          matched = suffixIndex.get(testId) ?? [];
        }
        if (matched.some((state) => state === "interpreted" || state === "emitted" || state === "osr")) {
          contradictoryCount++;
        }
      }
      if (completionCount > 0 && failed === 0) {
        errors.push(`${completionCount} completion diagnostic(s) recorded while summary.failed is 0`);
      }
      if (contradictoryCount > 0) {
        errors.push(`${contradictoryCount} completion diagnostic(s) contradict non-failed case_results state`);
      }
    }
  }
  return errors;
}

function parseReftestCase(raw: JsonValue, context: string): ReftestCase {
  const row = asObject(raw, context);
  const hashes = row["artifact_hashes"] === undefined ? {} : asObject(row["artifact_hashes"], `${context}.artifact_hashes`);
  const name = asString(row["name"], `${context}.name`);
  const status = asString(row["status"], `${context}.status`);
  if (status !== "pass" && status !== "fail" && status !== "skip" && status !== "error") {
    throw new Error(`${context}: unknown reftest status '${status}'`);
  }
  return {
    name,
    status,
    threshold: optionalInt(row, "threshold", 0, context),
    pixelBudget: optionalInt(row, "pixel_budget", 0, context),
    differingPixels: optionalInt(row, "differing_pixels", 0, context),
    maxChannelDelta: optionalInt(row, "max_channel_delta", 0, context),
    actualNonBackgroundPixels: optionalInt(row, "actual_non_background_pixels", 0, context),
    expectedNonBackgroundPixels: optionalInt(row, "expected_non_background_pixels", 0, context),
    actualHash: optionalString(hashes, "actual", ""),
    expectedHash: optionalString(hashes, "expected", ""),
    actualScriptsExecuted: optionalInt(row, "actual_scripts_executed", 0, context),
    expectedScriptsExecuted: optionalInt(row, "expected_scripts_executed", 0, context),
    actualScriptErrors: optionalInt(row, "actual_script_errors", 0, context),
    expectedScriptErrors: optionalInt(row, "expected_script_errors", 0, context),
    actualUnsupportedSvgElements: optionalInt(row, "actual_unsupported_svg_elements", 0, context),
    expectedUnsupportedSvgElements: optionalInt(row, "expected_unsupported_svg_elements", 0, context),
    actualSize: optionalString(row, "actual_size", ""),
    expectedSize: optionalString(row, "expected_size", ""),
  };
}

function parseReftest(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const suite = asString(doc["suite"], `${path}.suite`);
  const rawTests = asArray(doc["tests"], `${path}.tests`);
  const cases = rawTests.map((item, index) => parseReftestCase(item, `${path}.tests[${index}]`));
  const passed = requireInt(doc, "passed", path);
  const failed = requireInt(doc, "failed", path);
  const errors = requireInt(doc, "errors", path);
  const skipped = requireInt(doc, "skipped", path);
  const counts: ConformanceCounts = {
    passed,
    failed,
    errors,
    skipped,
    unrun: 0,
    manual: 0,
    total: passed + failed + errors + skipped,
  };
  const reconciliationErrors = reconcileReftestCounts(cases, counts);
  const policyValue = doc["policy"] === undefined ? null : doc["policy"];
  const policy = policyValue === null ? "{}" : stableJson(policyValue);
  const viewportValue = doc["viewport"] === undefined ? null : doc["viewport"];
  const viewport = viewportValue === null ? "{}" : stableJson(viewportValue);
  const observation = baseObservation(
    path,
    hash,
    "reftest",
    schema,
    `reftest/${suite}`,
    `WPT reftest ${suite}`,
    "conformance",
    reconciliationErrors.length > 0 ? "fail" : computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed + errors;
  observation.reconciliationErrors = reconciliationErrors;
  observation.summary =
    reconciliationErrors.length > 0
      ? `reconciliation rejected: ${reconciliationErrors.join("; ")}`
      : countSummary(counts);
  let pixelIdentical = 0;
  const failures: FailureCandidate[] = [];
  for (const row of cases) {
    if (row.status === "pass" && row.actualHash.length > 0 && row.actualHash === row.expectedHash) {
      pixelIdentical++;
    }
    if (row.status === "fail" || row.status === "error") {
      failures.push({
        id: `reftest/${suite}/${row.name}`,
        detail: `${row.name}: ${row.status} (differing_pixels=${row.differingPixels}, max_channel_delta=${row.maxChannelDelta})`,
        testsBlocked: 1,
        sitesBlocked: 0,
        priority: false,
        owner: "rendering",
      });
    }
  }
  const reftest: ReftestReceiptData = { suite, policy, viewport, cases };
  observation.reftest = reftest;
  observation.failures = failures;
  observation.numbers = [
    {
      id: `reftest.${suite}.pixel_identical`,
      label: `WPT reftest ${suite} pixel-identical pairs`,
      value: pixelIdentical,
      unit: "pairs",
      direction: "higher-is-better",
      section: "conformance",
    },
    {
      id: `reftest.${suite}.pass_rate`,
      label: `WPT reftest ${suite} pass rate`,
      value: counts.total > 0 ? Number(((counts.passed / counts.total) * 100).toFixed(2)) : 0,
      unit: "%",
      direction: "higher-is-better",
      section: "conformance",
    },
  ];
  return [observation];
}

function parseTierStates(rawCases: JsonObject, tier: string, context: string): Map<string, string> {
  const states = new Map<string, string>();
  for (const name of Object.keys(rawCases).toSorted()) {
    const value = rawCases[name];
    if (value === undefined) continue;
    const cells = asObject(value, `${context}.case_results.${name}`);
    const state = cells[tier];
    if (state === undefined || state === null) continue;
    states.set(name, asString(state, `${context}.case_results.${name}.${tier}`));
  }
  return states;
}

function parseTest262(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const tiers = requireObject(doc, "tiers", path);
  const rawCases = requireObject(doc, "case_results", path);
  const engineSha = optionalSha(doc, "engineSha", path);
  const recordedAt = optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", ""));
  const basename = stem(path);
  const isFullCorpus = basename.startsWith("test262-full");
  const subsetLabel = isFullCorpus ? "full" : basename;
  const observations: ReceiptObservation[] = [];
  for (const tier of Object.keys(tiers).toSorted()) {
    const summary = asObject(tiers[tier], `${path}.tiers.${tier}`);
    const passed = requireInt(summary, "passed", `${path}.tiers.${tier}`);
    const total = requireInt(summary, "total", `${path}.tiers.${tier}`);
    // Some all-tier orchestrator receipts omit `failed` and record only
    // `passed`/`total` plus deoptimized/unavailable buckets. Every case that
    // did not pass stays in the whole-corpus denominator and counts as failed.
    const failed =
      summary["failed"] === undefined || summary["failed"] === null
        ? Math.max(0, total - passed)
        : requireInt(summary, "failed", `${path}.tiers.${tier}`);
    const errors = optionalInt(summary, "harness_errors", 0, `${path}.tiers.${tier}`);
    const counts: ConformanceCounts = {
      passed,
      failed,
      errors,
      skipped: 0,
      unrun: 0,
      manual: 0,
      total,
    };
    const states = parseTierStates(rawCases, tier, path);
    const reconciliationErrors = reconcileTest262Tier(
      tier,
      summary,
      states,
      doc["diagnostic_samples"],
      `${path}.tiers.${tier}`,
    );
    const gateId = isFullCorpus
      ? `test262/full/${tier}`
      : `test262/subset/${subsetLabel}/${tier}`;
    const observation = baseObservation(
      path,
      hash,
      "test262",
      "aux-engine-test262",
      gateId,
      isFullCorpus
        ? `Test262 ${tier} (full corpus)`
        : `Test262 ${tier} (${subsetLabel})`,
      "conformance",
      reconciliationErrors.length > 0 ? "fail" : computedCountStatus(counts),
      engineSha,
      recordedAt,
    );
    observation.counts = counts;
    observation.executed = passed + failed + errors;
    observation.reconciliationErrors = reconciliationErrors;
    observation.summary =
      reconciliationErrors.length > 0
        ? `reconciliation rejected: ${reconciliationErrors.join("; ")}`
        : `${countSummary(counts)} (${subsetLabel})`;
    const test262: Test262ReceiptData = { tier, caseStates: states };
    observation.test262 = test262;
    const failures: FailureCandidate[] = [];
    let explicitFailures = 0;
    for (const [name, state] of [...states.entries()].toSorted((a, b) => a[0].localeCompare(b[0]))) {
      if (state === "failed") {
        explicitFailures++;
        failures.push({
          id: `test262/${tier}/${name}`,
          detail: `${name}: failed on ${tier}`,
          testsBlocked: 1,
          sitesBlocked: 0,
          priority: false,
          owner: "js-vm",
        });
      }
    }
    if (failed > explicitFailures) {
      failures.push({
        id: `test262/${tier}/unattributed`,
        detail: `${failed - explicitFailures} additional failed cases are counted by the tier summary without a per-case failure row`,
        testsBlocked: failed - explicitFailures,
        sitesBlocked: 0,
        priority: false,
        owner: "js-vm",
      });
    }
    if (errors > 0) {
      failures.push({
        id: `test262/${tier}/harness-errors`,
        detail: `${errors} Test262 harness errors on ${tier}`,
        testsBlocked: errors,
        sitesBlocked: 0,
        priority: false,
        owner: "js-vm",
      });
    }
    observation.failures = failures;
    const emitted = optionalInt(summary, "emitted", 0, `${path}.tiers.${tier}`);
    const osr = optionalInt(summary, "osr", 0, `${path}.tiers.${tier}`);
    const deoptimized = optionalInt(summary, "deoptimized", 0, `${path}.tiers.${tier}`);
    const unavailable = optionalInt(summary, "unavailable", 0, `${path}.tiers.${tier}`);
    const prefix = isFullCorpus ? `test262.full.${tier}` : `test262.${subsetLabel}.${tier}`;
    observation.numbers = [
      {
        id: `${prefix}.pass_rate`,
        label: `${observation.title} pass rate`,
        value: total > 0 ? Number(((passed / total) * 100).toFixed(3)) : 0,
        unit: "%",
        direction: "higher-is-better",
        section: "conformance",
      },
      {
        id: `${prefix}.emitted`,
        label: `${observation.title} emitted cases`,
        value: emitted,
        unit: "cases",
        direction: "higher-is-better",
        section: "conformance",
      },
      {
        id: `${prefix}.osr`,
        label: `${observation.title} OSR passes`,
        value: osr,
        unit: "cases",
        direction: "higher-is-better",
        section: "conformance",
      },
      {
        id: `${prefix}.deoptimized`,
        label: `${observation.title} deoptimized cases`,
        value: deoptimized,
        unit: "cases",
        direction: "informational",
        section: "conformance",
      },
      {
        id: `${prefix}.unavailable`,
        label: `${observation.title} unavailable cases`,
        value: unavailable,
        unit: "cases",
        direction: "lower-is-better",
        section: "conformance",
      },
    ];
    observations.push(observation);
  }
  return observations;
}

function parseIdlharness(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const totals = requireObject(doc, "totals", path);
  const passed = requireInt(totals, "pass", `${path}.totals`);
  const failed = requireInt(totals, "fail", `${path}.totals`);
  const errors = requireInt(totals, "error", `${path}.totals`);
  const skipped = optionalInt(totals, "unsupported", 0, `${path}.totals`);
  const subtests = requireInt(totals, "subtests", `${path}.totals`);
  const counts: ConformanceCounts = { passed, failed, errors, skipped, unrun: 0, manual: 0, total: subtests };
  const tests = normalizeTestPath(asString(doc["tests"], `${path}.tests`));
  const observation = baseObservation(
    path,
    hash,
    "wpt-idlharness",
    schema,
    `wpt-idlharness/${tests}`,
    `WPT idlharness ${tests}`,
    "conformance",
    computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed + errors;
  observation.summary = countSummary(counts);
  const cases = new Map<string, SubtestCaseState>();
  const failures: FailureCandidate[] = [];
  for (const [fileIndex, rawFile] of asArray(doc["files"], `${path}.files`).entries()) {
    const file = asObject(rawFile, `${path}.files[${fileIndex}]`);
    const filePath = optionalString(file, "path", `file-${fileIndex}`);
    const rawSubtests = optionalArray(file, "subtests", `${path}.files[${fileIndex}]`);
    const failedNames: string[] = [];
    for (const [subtestIndex, rawSubtest] of rawSubtests.entries()) {
      const subtest = asObject(rawSubtest, `${path}.files[${fileIndex}].subtests[${subtestIndex}]`);
      const name = asString(subtest["name"], `${path}.files[${fileIndex}].subtests[${subtestIndex}].name`);
      const status = asString(subtest["status"], `${path}.files[${fileIndex}].subtests[${subtestIndex}].status`);
      const message = optionalString(subtest, "message", "");
      const key = `${filePath}::${name}`;
      cases.set(key, { status, message });
      if (status === "FAIL" || status === "ERROR") failedNames.push(name);
    }
    if (failedNames.length > 0) {
      const sample = failedNames.slice(0, 3).join("; ");
      failures.push({
        id: `idlharness/${tests}/${filePath}`,
        detail: `${filePath}: ${failedNames.length} failing/error subtests${sample.length > 0 ? ` (samples: ${sample})` : ""}`,
        testsBlocked: failedNames.length,
        sitesBlocked: 0,
        priority: false,
        owner: "webidl",
      });
    }
  }
  const subtestsData: SubtestReceiptData = { cases };
  observation.subtests = subtestsData;
  observation.failures = failures;
  const missingInterfaces = optionalArray(doc, "missing_interfaces", path).length;
  observation.numbers = [
    {
      id: `wpt-idlharness.${tests}.pass_rate`,
      label: `${observation.title} pass rate`,
      value: subtests > 0 ? Number(((passed / subtests) * 100).toFixed(2)) : 0,
      unit: "%",
      direction: "higher-is-better",
      section: "conformance",
    },
    {
      id: `wpt-idlharness.${tests}.missing_interfaces`,
      label: `${observation.title} missing interfaces`,
      value: missingInterfaces,
      unit: "interfaces",
      direction: "lower-is-better",
      section: "conformance",
    },
  ];
  return [observation];
}

function parseWptDom(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const totals = requireObject(doc, "totals", path);
  const passed = requireInt(totals, "pass", `${path}.totals`);
  const failed = requireInt(totals, "fail", `${path}.totals`);
  const errors = requireInt(totals, "error", `${path}.totals`);
  const skipped = optionalInt(totals, "unsupported", 0, `${path}.totals`);
  const subtests = requireInt(totals, "subtests", `${path}.totals`);
  const counts: ConformanceCounts = { passed, failed, errors, skipped, unrun: 0, manual: 0, total: subtests };
  const tests = normalizeTestPath(asString(doc["tests"], `${path}.tests`));
  const schemaValue = doc["schema"];
  const schema = schemaValue === undefined || schemaValue === null ? "1" : String(asNumber(schemaValue, `${path}.schema`));
  const observation = baseObservation(
    path,
    hash,
    "wpt-dom",
    `aux-engine/wpt-testharness/${schema}`,
    `wpt/${tests}`,
    `WPT ${tests} testharness`,
    "conformance",
    computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed + errors;
  observation.summary = countSummary(counts);
  const cases = new Map<string, SubtestCaseState>();
  const failures: FailureCandidate[] = [];
  for (const [fileIndex, rawFile] of asArray(doc["files"], `${path}.files`).entries()) {
    const file = asObject(rawFile, `${path}.files[${fileIndex}]`);
    const filePath = optionalString(file, "path", `file-${fileIndex}`);
    const rawSubtests = optionalArray(file, "subtests", `${path}.files[${fileIndex}]`);
    const failedNames: string[] = [];
    for (const [subtestIndex, rawSubtest] of rawSubtests.entries()) {
      const subtest = asObject(rawSubtest, `${path}.files[${fileIndex}].subtests[${subtestIndex}]`);
      const name = asString(subtest["name"], `${path}.files[${fileIndex}].subtests[${subtestIndex}].name`);
      const status = asString(subtest["status"], `${path}.files[${fileIndex}].subtests[${subtestIndex}].status`);
      const message = optionalString(subtest, "message", "");
      const key = `${filePath}::${name}`;
      cases.set(key, { status, message });
      if (status === "FAIL" || status === "ERROR") failedNames.push(name);
    }
    if (failedNames.length > 0) {
      const sample = failedNames.slice(0, 3).join("; ");
      failures.push({
        id: `wpt/${tests}/${filePath}`,
        detail: `${filePath}: ${failedNames.length} failing/error subtests${sample.length > 0 ? ` (samples: ${sample})` : ""}`,
        testsBlocked: failedNames.length,
        sitesBlocked: 0,
        priority: false,
        owner: "web-platform",
      });
    }
  }
  observation.subtests = { cases };
  observation.failures = failures;
  observation.numbers = [
    {
      id: `wpt.${tests}.pass_rate`,
      label: `${observation.title} pass rate`,
      value: subtests > 0 ? Number(((passed / subtests) * 100).toFixed(2)) : 0,
      unit: "%",
      direction: "higher-is-better",
      section: "conformance",
    },
  ];
  return [observation];
}

function parseWptRows(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const suite = asString(doc["suite"], `${path}.suite`);
  const totals = requireObject(doc, "totals", path);
  const passed = requireInt(totals, "pass", `${path}.totals`);
  const failed = requireInt(totals, "fail", `${path}.totals`);
  const measured = requireInt(totals, "measured", `${path}.totals`);
  const unclaimed = optionalInt(totals, "unclaimed", 0, `${path}.totals`);
  const counts: ConformanceCounts = {
    passed,
    failed,
    errors: 0,
    skipped: unclaimed,
    unrun: 0,
    manual: 0,
    total: measured + unclaimed,
  };
  const observations: ReceiptObservation[] = [];
  const observation = baseObservation(
    path,
    hash,
    "wpt-rows",
    "aux-engine/wpt-rows",
    `wpt-rows/${suite}`,
    `WPT rows ${suite}`,
    "conformance",
    computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed;
  observation.summary =
    unclaimed > 0
      ? `${passed}/${measured} measured passed, ${failed} failed, ${unclaimed} unclaimed of ${counts.total}`
      : `${passed}/${measured} measured passed, ${failed} failed`;
  const failures: FailureCandidate[] = [];
  const rowsRaw = doc["rows"];
  if (rowsRaw !== undefined && rowsRaw !== null) {
    const rows = asObject(rowsRaw, `${path}.rows`);
    for (const name of Object.keys(rows).toSorted()) {
      const value = rows[name];
      if (value === undefined) continue;
      const row = asObject(value, `${path}.rows.${name}`);
      const rowFail = optionalInt(row, "fail", 0, `${path}.rows.${name}`);
      if (rowFail > 0) {
        failures.push({
          id: `wpt-rows/${suite}/${name}`,
          detail: `${name}: ${rowFail} failed rows`,
          testsBlocked: rowFail,
          sitesBlocked: 0,
          priority: false,
          owner: suite.includes("url") ? "url" : suite.includes("encoding") ? "encoding" : "network",
        });
      }
    }
  }
  if (failed > 0 && failures.length === 0) {
    failures.push({
      id: `wpt-rows/${suite}/failures`,
      detail: `${failed} failed rows in ${suite}`,
      testsBlocked: failed,
      sitesBlocked: 0,
      priority: false,
      owner: "web-platform",
    });
  }
  observation.failures = failures;
  observation.numbers = [
    {
      id: `wpt-rows.${suite}.measured`,
      label: `${suite} measured rows`,
      value: measured,
      unit: "rows",
      direction: "higher-is-better",
      section: "conformance",
    },
    {
      id: `wpt-rows.${suite}.unclaimed`,
      label: `${suite} unclaimed rows`,
      value: unclaimed,
      unit: "rows",
      direction: "lower-is-better",
      section: "conformance",
    },
  ];
  observations.push(observation);
  return observations;
}

function compatMetricPoint(
  metrics: JsonObject,
  key: string,
  label: string,
  direction: DataPoint["direction"],
  idSuffix: string,
  section: DataPoint["section"],
): DataPoint | null {
  const value = metrics[key];
  if (value === undefined || value === null) return null;
  return {
    id: `compat.${idSuffix}`,
    label,
    value: asNumber(value, `metrics.${key}`),
    unit: idSuffix.includes("fidelity") ? "score" : "sites",
    direction,
    section,
  };
}

function parseCompat(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const metrics = requireObject(doc, "metrics", path);
  const totalSites = requireInt(metrics, "totalSites", `${path}.metrics`);
  const crashes = optionalInt(metrics, "crashes", 0, `${path}.metrics`);
  const timeouts = optionalInt(metrics, "timeouts", 0, `${path}.metrics`);
  const runLabel = optionalString(doc, "runLabel", stem(path));
  const checks: ReceiptCheck[] = [
    {
      id: "complete-corpus",
      status: totalSites > 0 ? "pass" : "fail",
      detail: `${totalSites} sites kept in denominator`,
    },
    {
      id: "zero-crashes",
      status: crashes === 0 ? "pass" : "fail",
      detail: `${crashes} crashes`,
    },
    {
      id: "zero-timeouts",
      status: timeouts === 0 ? "pass" : "fail",
      detail: `${timeouts} timeouts`,
    },
  ];
  const failedCheck = checks.some((check) => check.status === "fail");
  const observation = baseObservation(
    path,
    hash,
    "compat-lab",
    schema,
    `compat-lab/${totalSites}-sites`,
    `Compat lab ${totalSites}-site run (${runLabel})`,
    "benchmark",
    failedCheck ? "fail" : "pass",
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.checks = checks;
  observation.summary = `${totalSites} sites: ${optionalNumber(metrics, "meaningfulRendersDesktop", 0)} meaningful desktop, ${optionalNumber(metrics, "recognizablyCorrectDesktop", 0)} recognizable desktop, ${timeouts} timeouts, ${crashes} crashes`;
  const failures: FailureCandidate[] = [];
  for (const [index, rawCluster] of asArray(doc["rootCauseClusters"] ?? [], `${path}.rootCauseClusters`).entries()) {
    const cluster = asObject(rawCluster, `${path}.rootCauseClusters[${index}]`);
    const bucket = asString(cluster["bucket"], `${path}.rootCauseClusters[${index}].bucket`);
    if (bucket === "healthy-or-minor-diff") continue;
    const count = optionalInt(cluster, "count", 0, `${path}.rootCauseClusters[${index}]`);
    const priorityCount = optionalInt(cluster, "priorityCount", 0, `${path}.rootCauseClusters[${index}]`);
    const sampleSites = optionalArray(cluster, "sampleSites", `${path}.rootCauseClusters[${index}]`)
      .map((item) => asString(item, `${path}.rootCauseClusters[${index}].sampleSites`))
      .join(", ");
    failures.push({
      id: `compat/${runLabel}/${bucket}`,
      detail: `${bucket}: ${count} sites (${priorityCount} priority)${sampleSites.length > 0 ? `; samples: ${sampleSites}` : ""}`,
      testsBlocked: count,
      sitesBlocked: count,
      priority: priorityCount > 0,
      owner: optionalString(cluster, "ownerHint", "unknown"),
    });
  }
  if (timeouts > 0) {
    failures.push({
      id: `compat/${runLabel}/timeouts`,
      detail: `${timeouts} site render timeouts`,
      testsBlocked: timeouts,
      sitesBlocked: timeouts,
      priority: false,
      owner: "runtime-net",
    });
  }
  if (crashes > 0) {
    failures.push({
      id: `compat/${runLabel}/crashes`,
      detail: `${crashes} site crashes`,
      testsBlocked: crashes,
      sitesBlocked: crashes,
      priority: false,
      owner: "runtime-net",
    });
  }
  observation.failures = failures;
  const numericSpecs: Array<[string, string, DataPoint["direction"], string, DataPoint["section"]]> = [
    ["meaningfulRendersDesktop", "Meaningful desktop renders", "higher-is-better", "meaningful_desktop", "benchmarks"],
    ["recognizablyCorrectDesktop", "Recognizable desktop renders", "higher-is-better", "recognizable_desktop", "benchmarks"],
    ["recognizablyCorrectBoth", "Recognizable at both widths", "higher-is-better", "recognizable_both", "benchmarks"],
    ["interactionReadyDesktop", "Interaction-ready desktop sites", "higher-is-better", "interaction_ready_desktop", "benchmarks"],
    ["meanVisualFidelityDesktop", "Mean desktop visual fidelity", "higher-is-better", "mean_fidelity_desktop", "benchmarks"],
    ["priorityMeaningfulDesktop", "Priority sites meaningful desktop", "higher-is-better", "priority_meaningful_desktop", "benchmarks"],
    ["priorityRecognizableDesktop", "Priority sites recognizable desktop", "higher-is-better", "priority_recognizable_desktop", "benchmarks"],
    ["crashes", "Compat lab crashes", "lower-is-better", "crashes", "performance"],
    ["timeouts", "Compat lab timeouts", "lower-is-better", "timeouts", "performance"],
  ];
  const numbers: DataPoint[] = [
    {
      id: "compat.total_sites",
      label: "Compat corpus denominator",
      value: totalSites,
      unit: "sites",
      direction: "informational",
      section: "benchmarks",
    },
  ];
  for (const [key, label, direction, suffix, section] of numericSpecs) {
    const point = compatMetricPoint(metrics, key, label, direction, suffix, section);
    if (point !== null) numbers.push(point);
  }
  observation.numbers = numbers;
  return [observation];
}

function parseNativeJourney(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const rawJourneys = asArray(doc["journeys"], `${path}.journeys`);
  const total = rawJourneys.length;
  let passed = 0;
  let failed = 0;
  let skipped = 0;
  const failures: FailureCandidate[] = [];
  let totalElapsedMs = 0;
  let crashes = 0;
  let timeouts = 0;
  for (const [index, rawJourney] of rawJourneys.entries()) {
    const journey = asObject(rawJourney, `${path}.journeys[${index}]`);
    const id = asString(journey["id"], `${path}.journeys[${index}].id`);
    const status = asString(journey["status"], `${path}.journeys[${index}].status`);
    const priority = journey["priority"] === true;
    totalElapsedMs += optionalNumber(journey, "elapsedMs", 0);
    if (journey["crashed"] === true) crashes++;
    if (journey["timedOut"] === true) timeouts++;
    if (status === "passed") {
      passed++;
    } else if (status === "blocked-external") {
      skipped++;
      failures.push({
        id: `native/${stem(path)}/${id}`,
        detail: `${id}: blocked-external (${optionalString(journey, "detail", "")})`,
        testsBlocked: 1,
        sitesBlocked: 1,
        priority,
        owner: "external-gate",
      });
    } else {
      failed++;
      failures.push({
        id: `native/${stem(path)}/${id}`,
        detail: `${id}: ${status} (${optionalString(journey, "detail", "")})`,
        testsBlocked: 1,
        sitesBlocked: 1,
        priority,
        owner: "browser-product",
      });
    }
  }
  const counts: ConformanceCounts = { passed, failed, errors: 0, skipped, unrun: 0, manual: 0, total };
  const runLabel = optionalString(doc, "runLabel", stem(path));
  const observation = baseObservation(
    path,
    hash,
    "native-journey",
    schema,
    `native-journeys/${total}`,
    `Native shell journeys (${runLabel})`,
    "benchmark",
    computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed;
  observation.summary = `${passed}/${total} journeys passed, ${failed} failed, ${skipped} blocked-external`;
  observation.failures = failures;
  const dual = doc["dualScoringSummary"];
  const numbers: DataPoint[] = [
    {
      id: "native.passed",
      label: "Native shell journeys passed",
      value: passed,
      unit: "journeys",
      direction: "higher-is-better",
      section: "benchmarks",
    },
    {
      id: "native.crashes",
      label: "Native journey crashes",
      value: crashes,
      unit: "crashes",
      direction: "lower-is-better",
      section: "performance",
    },
    {
      id: "native.timeouts",
      label: "Native journey timeouts",
      value: timeouts,
      unit: "timeouts",
      direction: "lower-is-better",
      section: "performance",
    },
    {
      id: "native.mean_elapsed_ms",
      label: "Native journey mean elapsed time",
      value: total > 0 ? Number((totalElapsedMs / total).toFixed(1)) : 0,
      unit: "ms",
      direction: "lower-is-better",
      section: "performance",
    },
  ];
  if (dual !== undefined && dual !== null) {
    const dualObj = asObject(dual, `${path}.dualScoringSummary`);
    const strict = dualObj["strict"];
    if (strict !== undefined && strict !== null) {
      const strictObj = asObject(strict, `${path}.dualScoringSummary.strict`);
      numbers.push({
        id: "native.strict_passed",
        label: "Native shell strict v3 journeys passed",
        value: optionalNumber(strictObj, "allPassed", 0),
        unit: "journeys",
        direction: "higher-is-better",
        section: "benchmarks",
      });
      numbers.push({
        id: "native.strict_denominator",
        label: "Native shell strict v3 journey denominator",
        value: optionalNumber(strictObj, "allDenominator", total),
        unit: "journeys",
        direction: "informational",
        section: "benchmarks",
      });
    }
  }
  observation.numbers = numbers;
  return [observation];
}

function parseInteractionFixtures(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const summary = requireObject(doc, "summary", path);
  const total = requireInt(summary, "totalFixtures", `${path}.summary`);
  const passed = requireInt(summary, "auxZeroScriptErrors", `${path}.summary`);
  const failed = Math.max(0, total - passed);
  const counts: ConformanceCounts = { passed, failed, errors: 0, skipped: 0, unrun: 0, manual: 0, total };
  const observation = baseObservation(
    path,
    hash,
    "interaction-fixtures",
    schema,
    `compat-interaction/${total}-fixtures`,
    `Controlled interaction fixtures (${stem(path)})`,
    "benchmark",
    computedCountStatus(counts),
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.counts = counts;
  observation.executed = passed + failed;
  observation.summary = `${passed}/${total} fixtures zero script errors`;
  observation.numbers = [
    {
      id: "interaction.fixtures_zero_errors",
      label: "Controlled interaction fixtures with zero script errors",
      value: passed,
      unit: "fixtures",
      direction: "higher-is-better",
      section: "benchmarks",
    },
  ];
  return [observation];
}

function checkStatusFromPerfGate(value: JsonValue, context: string): GateStatus {
  if (tagOf(value) === "[object String]") {
    const raw = asString(value, context);
    if (raw === "pass") return "pass";
    if (raw === "fail") return "fail";
    if (raw === "pending" || raw === "pending_lab" || raw === "pending-lab") return "pending";
    return "fail";
  }
  const obj = asObject(value, context);
  const result = optionalString(obj, "result", "");
  if (result === "pass") return "pass";
  if (result === "fail") return "fail";
  return "pending";
}

function parsePerfLab(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const rawGates = requireObject(doc, "gates", path);
  const checks: ReceiptCheck[] = [];
  for (const id of Object.keys(rawGates).toSorted()) {
    const value = rawGates[id];
    if (value === undefined) continue;
    const rawStatus = checkStatusFromPerfGate(value, `${path}.gates.${id}`);
    let detail = "";
    if (tagOf(value) === "[object Object]") {
      detail = optionalString(asObject(value, `${path}.gates.${id}`), "detail", "");
    }
    // Per ROADMAP §9.1 and §9.3 #5, memory, frame, and energy checks lack
    // negative controls until TRUTH-16/17/18 land and stay unmeasured.
    const lacksNegativeControl =
      id.startsWith("memory_") || id.startsWith("frames_") || id.startsWith("energy_");
    const status: GateStatus = lacksNegativeControl ? "unmeasured" : rawStatus;
    const finalDetail = lacksNegativeControl
      ? `${detail.length > 0 ? `${detail}; ` : ""}unmeasured: no negative control (pending TRUTH-16/17/18)`
      : detail;
    checks.push({ id, status, detail: finalDetail });
  }
  const hasFail = checks.some((check) => check.status === "fail");
  const hasIncomplete = checks.some(
    (check) =>
      check.status === "pending" ||
      check.status === "unmeasured" ||
      check.status === "inconclusive",
  );
  const status: GateStatus = hasFail ? "fail" : hasIncomplete ? "inconclusive" : "pass";
  const observation = baseObservation(
    path,
    hash,
    "perf-lab",
    schema,
    "perf-lab/local",
    "Deterministic local perf lab (startup, frames, memory, workload)",
    "performance",
    status,
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.checks = checks;
  const failedChecks = checks.filter((check) => check.status === "fail");
  observation.failures = failedChecks.map((check) => ({
    id: `perf-lab/local/${check.id}`,
    detail: `${check.id}: ${check.detail.length > 0 ? check.detail : "failed"}`,
    testsBlocked: 1,
    sitesBlocked: 0,
    priority: false,
    owner: "performance",
  }));
  const unmeasuredCount = checks.filter(
    (check) => check.status === "unmeasured" || check.status === "pending" || check.status === "inconclusive",
  ).length;
  observation.summary = `${checks.length - failedChecks.length - unmeasuredCount}/${checks.length} perf gates pass${unmeasuredCount > 0 ? `, ${unmeasuredCount} unmeasured/inconclusive` : ""}${failedChecks.length > 0 ? `, ${failedChecks.length} failed` : ""}`;
  const coldStart = requireObject(doc, "cold_start", path);
  const spare = requireObject(doc, "spare", path);
  const workload = requireObject(doc, "workload", path);
  const numbers: DataPoint[] = [
    {
      id: "pageLoad.cold_start_total_ms",
      label: "Cold start total time",
      value: Number((requireInt(coldStart, "total_ns", `${path}.cold_start`) / 1_000_000).toFixed(3)),
      unit: "ms",
      direction: "lower-is-better",
      section: "pageLoad",
    },
    {
      id: "pageLoad.cold_start_first_paint_ms",
      label: "Cold start to first paint",
      value: Number((requireInt(coldStart, "first_paint_ns", `${path}.cold_start`) / 1_000_000).toFixed(3)),
      unit: "ms",
      direction: "lower-is-better",
      section: "pageLoad",
    },
    {
      id: "pageLoad.cold_start_budget_ms",
      label: "Cold start budget",
      value: Number((requireInt(coldStart, "budget_ns", `${path}.cold_start`) / 1_000_000).toFixed(3)),
      unit: "ms",
      direction: "informational",
      section: "pageLoad",
    },
    {
      id: "performance.spare_assign_us",
      label: "Pre-warmed spare renderer assignment",
      value: Number((requireInt(spare, "assign_ns", `${path}.spare`) / 1_000).toFixed(2)),
      unit: "us",
      direction: "lower-is-better",
      section: "pageLoad",
    },
    {
      id: "performance.workload_ops_per_sec",
      label: "Local workload total throughput",
      value: Number(asNumber(workload["totals_ops_per_sec"], `${path}.workload.totals_ops_per_sec`).toFixed(2)),
      unit: "ops/s",
      direction: "higher-is-better",
      section: "performance",
    },
    {
      id: "performance.workload_p50_ms",
      label: "Local workload total p50",
      value: Number((asNumber(workload["totals_p50_ns"], `${path}.workload.totals_p50_ns`) / 1_000_000).toFixed(2)),
      unit: "ms",
      direction: "lower-is-better",
      section: "performance",
    },
    {
      id: "performance.workload_p99_ms",
      label: "Local workload total p99",
      value: Number((asNumber(workload["totals_p99_ns"], `${path}.workload.totals_p99_ns`) / 1_000_000).toFixed(2)),
      unit: "ms",
      direction: "lower-is-better",
      section: "performance",
    },
  ];
  for (const [index, rawFrame] of asArray(doc["frames"], `${path}.frames`).entries()) {
    const frame = asObject(rawFrame, `${path}.frames[${index}]`);
    const hz = optionalInt(frame, "hz", 0, `${path}.frames[${index}]`);
    numbers.push({
      id: `performance.frames_${hz}hz_dropped`,
      label: `Dropped frames at ${hz} Hz`,
      value: optionalInt(frame, "dropped", 0, `${path}.frames[${index}]`),
      unit: "frames",
      direction: "lower-is-better",
      section: "performance",
    });
  }
  for (const [index, rawMemory] of asArray(doc["memory"], `${path}.memory`).entries()) {
    const memory = asObject(rawMemory, `${path}.memory[${index}]`);
    const tabs = optionalInt(memory, "tabs", 0, `${path}.memory[${index}]`);
    numbers.push({
      id: `performance.memory_${tabs}tabs_bytes_per_tab`,
      label: `Rendered DOM memory at ${tabs} tabs`,
      value: optionalInt(memory, "bytes_per_tab", 0, `${path}.memory[${index}]`),
      unit: "bytes/tab",
      direction: "lower-is-better",
      section: "performance",
    });
  }
  for (const [index, rawEnergy] of asArray(doc["energy"], `${path}.energy`).entries()) {
    const energy = asObject(rawEnergy, `${path}.energy[${index}]`);
    const activeTabs = optionalInt(energy, "active_tabs", 0, `${path}.energy[${index}]`);
    const occludedTabs = optionalInt(energy, "occluded_tabs", 0, `${path}.energy[${index}]`);
    numbers.push({
      id: `performance.energy_${activeTabs}_active_${occludedTabs}_occluded_cpu_ms_per_s`,
      label: `CPU ms/s with ${activeTabs} active / ${occludedTabs} occluded tabs`,
      value: optionalNumber(energy, "cpu_ms_per_s", 0),
      unit: "ms/s",
      direction: "lower-is-better",
      section: "performance",
    });
  }
  observation.numbers = numbers;
  return [observation];
}

function parsePerfRss(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const rawTargets = asArray(doc["targetBenchmarks"], `${path}.targetBenchmarks`);
  const stress = requireObject(doc, "stability500OpStress", path);
  const crashes = optionalInt(stress, "crashes", 0, `${path}.stability500OpStress`);
  const serveOk = optionalInt(stress, "serveOpsSucceeded", 0, `${path}.stability500OpStress`) ===
    optionalInt(stress, "serveOpsTotal", 0, `${path}.stability500OpStress`);
  const navOk = optionalInt(stress, "navRendersSucceeded", 0, `${path}.stability500OpStress`) ===
    optionalInt(stress, "navRendersTotal", 0, `${path}.stability500OpStress`);
  const checks: ReceiptCheck[] = [
    { id: "zero-crashes", status: crashes === 0 ? "pass" : "fail", detail: `${crashes} crashes` },
    { id: "serve-stress", status: serveOk ? "pass" : "fail", detail: `${optionalInt(stress, "serveOpsSucceeded", 0, `${path}.stability500OpStress`)}/${optionalInt(stress, "serveOpsTotal", 0, `${path}.stability500OpStress`)} serve ops` },
    { id: "navigation-stress", status: navOk ? "pass" : "fail", detail: `${optionalInt(stress, "navRendersSucceeded", 0, `${path}.stability500OpStress`)}/${optionalInt(stress, "navRendersTotal", 0, `${path}.stability500OpStress`)} nav renders` },
  ];
  const status: GateStatus = checks.some((check) => check.status === "fail") ? "fail" : "pass";
  const observation = baseObservation(
    path,
    hash,
    "perf-rss",
    schema,
    "perf-rss/preview",
    `Preview perf & RSS (${stem(path)})`,
    "performance",
    status,
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "generatedAt", optionalString(doc, "recordedAt", "")),
  );
  observation.checks = checks;
  observation.failures = checks
    .filter((check) => check.status === "fail")
    .map((check) => ({
      id: `perf-rss/preview/${check.id}`,
      detail: `${check.id}: ${check.detail}`,
      testsBlocked: 1,
      sitesBlocked: 0,
      priority: false,
      owner: "performance",
    }));
  observation.summary = `${rawTargets.length} targets; serve ${optionalInt(stress, "serveOpsSucceeded", 0, `${path}.stability500OpStress`)}/${optionalInt(stress, "serveOpsTotal", 0, `${path}.stability500OpStress`)}, nav ${optionalInt(stress, "navRendersSucceeded", 0, `${path}.stability500OpStress`)}/${optionalInt(stress, "navRendersTotal", 0, `${path}.stability500OpStress`)}, ${crashes} crashes`;
  const numbers: DataPoint[] = [];
  for (const [index, rawTarget] of rawTargets.entries()) {
    const target = asObject(rawTarget, `${path}.targetBenchmarks[${index}]`);
    const name = asString(target["target"], `${path}.targetBenchmarks[${index}].target`);
    const targetNumber = (key: string, label: string, unit: string, direction: DataPoint["direction"], section: DataPoint["section"]): void => {
      const value = target[key];
      if (value === undefined || value === null) return;
      numbers.push({
        id: `perf-rss.${name}.${key}`,
        label: `${name}: ${label}`,
        value: asNumber(value, `${path}.targetBenchmarks[${index}].${key}`),
        unit,
        direction,
        section,
      });
    };
    targetNumber("auxWarmMedianMs", "Aux warm median load", "ms", "lower-is-better", "pageLoad");
    targetNumber("chromeWarmMedianMs", "Chrome warm median load", "ms", "lower-is-better", "pageLoad");
    targetNumber("auxPeakRssMb", "Aux peak RSS", "MB", "lower-is-better", "performance");
    targetNumber("chromeProcessTreeRssMb", "Chrome process-tree RSS", "MB", "lower-is-better", "performance");
    targetNumber("auxVsChromeTreeRssPct", "Aux / Chrome process-tree RSS", "%", "lower-is-better", "performance");
  }
  numbers.push(
    {
      id: "perf-rss.stress_serve_ops_per_sec",
      label: "500-op stress serve throughput",
      value: optionalNumber(stress, "serveOpsPerSec", 0),
      unit: "ops/s",
      direction: "higher-is-better",
      section: "performance",
    },
    {
      id: "perf-rss.stress_crashes",
      label: "500-op stress crashes",
      value: crashes,
      unit: "crashes",
      direction: "lower-is-better",
      section: "performance",
    },
  );
  observation.numbers = numbers;
  return [observation];
}

function parseVerifyLog(text: string, path: string, hash: string): ReceiptObservation[] {
  let passed = 0;
  let failed = 0;
  let ignored = 0;
  let groups = 0;
  const failures: FailureCandidate[] = [];
  for (const line of text.split("\n")) {
    const resultMatch = /^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;/u.exec(line);
    if (resultMatch !== null) {
      groups++;
      passed += Number(resultMatch[1]);
      failed += Number(resultMatch[2]);
      ignored += Number(resultMatch[3]);
      continue;
    }
    const failMatch = /^test (\S+) \.\.\. FAILED$/u.exec(line);
    if (failMatch !== null) {
      failures.push({
        id: `ci/${stem(path)}/${failMatch[1]}`,
        detail: `${failMatch[1]}: FAILED`,
        testsBlocked: 1,
        sitesBlocked: 0,
        priority: false,
        owner: "ci",
      });
    }
  }
  let exitCode = 1;
  const exitMatch = /^VERIFY_EXIT:(\d+)$/mu.exec(text);
  if (exitMatch !== null) {
    exitCode = Number(exitMatch[1]);
  } else if (text.includes("All Aux Engine verification gates passed.")) {
    exitCode = 0;
  }
  const hostBlocked = text.includes("MTLCompilerService");
  const counts: ConformanceCounts = {
    passed,
    failed,
    errors: 0,
    skipped: ignored,
    unrun: 0,
    manual: 0,
    total: passed + failed + ignored,
  };
  const status: GateStatus =
    hostBlocked
      ? "inconclusive"
      : exitCode !== 0 || failed > 0
        ? "fail"
        : ignored > 0
          ? "inconclusive"
          : passed === 0
            ? "unrun"
            : "pass";
  let unsafeViolations = 0;
  const auditMatch = /Audit passed: (\d+) violations\./u.exec(text);
  if (auditMatch !== null) unsafeViolations = Number(auditMatch[1]);
  let unsafeUsed = 0;
  let unsafeBudget = 0;
  let ledgerCrates = 0;
  for (const match of text.matchAll(/^\s+(\S+)\s+tier=(\d+)\s+unsafe=(\d+)\/(\d+)$/gmu)) {
    ledgerCrates++;
    unsafeUsed += Number(match[3]);
    unsafeBudget += Number(match[4]);
  }
  let oxlintWarnings = 0;
  let oxlintErrors = 0;
  for (const match of text.matchAll(/Found (\d+) warnings and (\d+) errors\./gu)) {
    oxlintWarnings = Number(match[1]);
    oxlintErrors = Number(match[2]);
  }
  const platform = path.includes("linux-x86_64")
    ? "linux-x86_64"
    : path.includes("linux-arm64")
      ? "linux-arm64"
      : path.includes("macos-arm64")
        ? "macos-arm64"
        : stem(path);
  const dateMatch = /(\d{4}-\d{2}-\d{2})/u.exec(stem(path));
  const recordedAt = dateMatch === null ? "" : dateMatch[1];
  const observation = baseObservation(
    path,
    hash,
    "verify-log",
    "aux-engine/verify-log",
    `ci/${platform}`,
    `cargo xtask verify (${platform})`,
    "ci",
    status,
    "",
    recordedAt,
  );
  observation.counts = counts;
  observation.executed = passed + failed;
  observation.summary = hostBlocked
    ? `${passed} passed, ${failed} failed, ${ignored} ignored across ${groups} result groups; exit ${exitCode}; host-blocked (MTLCompilerService unavailable), not an engine verdict`
    : `${passed} passed, ${failed} failed, ${ignored} ignored across ${groups} result groups; exit ${exitCode}`;
  if (exitCode !== 0 && failures.length === 0 && !hostBlocked) {
    failures.push({
      id: `ci/${platform}/verify-exit`,
      detail: `cargo xtask verify exited ${exitCode}`,
      testsBlocked: Math.max(1, failed),
      sitesBlocked: 0,
      priority: false,
      owner: "ci",
    });
  }
  observation.failures = hostBlocked ? [] : failures;
  observation.numbers = [
    {
      id: `ci.${platform}.result_groups`,
      label: `Verify ${platform} result groups`,
      value: groups,
      unit: "groups",
      direction: "informational",
      section: "ci",
    },
    {
      id: `ci.${platform}.unsafe_violations`,
      label: `Verify ${platform} unsafe ledger violations`,
      value: unsafeViolations,
      unit: "violations",
      direction: "lower-is-better",
      section: "ci",
    },
    {
      id: `ci.${platform}.unsafe_blocks_used`,
      label: `Verify ${platform} unsafe blocks used`,
      value: unsafeUsed,
      unit: "blocks",
      direction: "lower-is-better",
      section: "ci",
    },
    {
      id: `ci.${platform}.unsafe_blocks_budget`,
      label: `Verify ${platform} unsafe blocks budget`,
      value: unsafeBudget,
      unit: "blocks",
      direction: "informational",
      section: "ci",
    },
    {
      id: `ci.${platform}.oxlint_warnings`,
      label: `Verify ${platform} Oxlint warnings`,
      value: oxlintWarnings,
      unit: "warnings",
      direction: "lower-is-better",
      section: "ci",
    },
    {
      id: `ci.${platform}.oxlint_errors`,
      label: `Verify ${platform} Oxlint errors`,
      value: oxlintErrors,
      unit: "errors",
      direction: "lower-is-better",
      section: "ci",
    },
  ];
  if (ledgerCrates > 0) {
    observation.numbers.push({
      id: `ci.${platform}.ledger_crates`,
      label: `Verify ${platform} ledgered Tier 1/2 crates`,
      value: ledgerCrates,
      unit: "crates",
      direction: "informational",
      section: "ci",
    });
  }
  return [observation];
}

function parseVerifyReceipt(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const platform = asString(doc["platform"], `${path}.platform`);
  const exit = requireInt(doc, "exit", path);
  const counts: ConformanceCounts = {
    passed: requireInt(doc, "passed", path),
    failed: requireInt(doc, "failed", path),
    errors: optionalInt(doc, "errors", 0, path),
    skipped: optionalInt(doc, "ignored", 0, path),
    unrun: 0,
    manual: 0,
    total: 0,
  };
  counts.total = counts.passed + counts.failed + counts.errors + counts.skipped;
  const computedStatus: GateStatus =
    exit !== 0 || counts.failed > 0 || counts.errors > 0
      ? "fail"
      : counts.skipped > 0
        ? "inconclusive"
        : counts.passed === 0
          ? "unrun"
          : "pass";
  const observation = baseObservation(
    path,
    hash,
    "verify-receipt",
    schema,
    `ci/${platform}`,
    optionalString(doc, "title", `cargo xtask verify (${platform})`),
    "ci",
    computedStatus,
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "recordedAt", optionalString(doc, "generatedAt", "")),
  );
  observation.counts = counts;
  observation.executed = counts.passed + counts.failed + counts.errors;
  observation.summary = `${counts.passed} passed, ${counts.failed} failed, ${counts.skipped} ignored; exit ${exit}`;
  const failures: FailureCandidate[] = [];
  for (const [index, rawFailure] of optionalArray(doc, "failures", path).entries()) {
    const failure = asObject(rawFailure, `${path}.failures[${index}]`);
    failures.push({
      id: `ci/${platform}/${optionalString(failure, "id", `failure-${index}`)}`,
      detail: optionalString(failure, "detail", "verify failure"),
      testsBlocked: optionalInt(failure, "testsBlocked", 1, `${path}.failures[${index}]`),
      sitesBlocked: optionalInt(failure, "sitesBlocked", 0, `${path}.failures[${index}]`),
      priority: optionalBoolean(failure, "priority", false),
      owner: optionalString(failure, "owner", "ci"),
    });
  }
  observation.failures = failures;
  const numbers: DataPoint[] = [
    {
      id: `ci.${platform}.unsafe_violations`,
      label: `Verify ${platform} unsafe ledger violations`,
      value: optionalInt(doc, "unsafeViolations", 0, path),
      unit: "violations",
      direction: "lower-is-better",
      section: "ci",
    },
    {
      id: `ci.${platform}.oxlint_warnings`,
      label: `Verify ${platform} Oxlint warnings`,
      value: optionalInt(doc, "oxlintWarnings", 0, path),
      unit: "warnings",
      direction: "lower-is-better",
      section: "ci",
    },
    {
      id: `ci.${platform}.oxlint_errors`,
      label: `Verify ${platform} Oxlint errors`,
      value: optionalInt(doc, "oxlintErrors", 0, path),
      unit: "errors",
      direction: "lower-is-better",
      section: "ci",
    },
  ];
  for (const [index, rawPoint] of optionalArray(doc, "numbers", path).entries()) {
    const point = asObject(rawPoint, `${path}.numbers[${index}]`);
    numbers.push(parseNumberPoint(point, `${path}.numbers[${index}]`));
  }
  observation.numbers = numbers;
  return [observation];
}

function parseNumberPoint(point: JsonObject, context: string): DataPoint {
  const id = asString(point["id"], `${context}.id`);
  const label = asString(point["label"], `${context}.label`);
  const value = asNumber(point["value"], `${context}.value`);
  const unit = optionalString(point, "unit", "");
  const directionRaw = optionalString(point, "direction", "informational");
  if (!isMetricDirection(directionRaw)) {
    throw new Error(`${context}.direction: unknown direction '${directionRaw}'`);
  }
  const sectionRaw = optionalString(point, "section", "performance");
  if (!isMetricSection(sectionRaw)) {
    throw new Error(`${context}.section: unknown section '${sectionRaw}'`);
  }
  return { id, label, value, unit, direction: directionRaw, section: sectionRaw };
}

function parseOptionalCounts(doc: JsonObject, context: string): ConformanceCounts | null {
  const raw = doc["counts"];
  if (raw === undefined || raw === null) return null;
  const obj = asObject(raw, `${context}.counts`);
  return {
    passed: requireInt(obj, "passed", `${context}.counts`),
    failed: requireInt(obj, "failed", `${context}.counts`),
    errors: optionalInt(obj, "errors", 0, `${context}.counts`),
    skipped: optionalInt(obj, "skipped", 0, `${context}.counts`),
    unrun: optionalInt(obj, "unrun", 0, `${context}.counts`),
    manual: optionalInt(obj, "manual", 0, `${context}.counts`),
    total: requireInt(obj, "total", `${context}.counts`),
  };
}

function parseMoonshotReceipt(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const schema = asString(doc["schema"], `${path}.schema`);
  const gate = asString(doc["gate"], `${path}.gate`);
  if (gate.length === 0) throw new Error(`${path}.gate: must not be empty`);
  const categoryRaw = optionalString(doc, "category", "conformance");
  if (!isGateCategory(categoryRaw)) {
    throw new Error(`${path}.category: unknown category '${categoryRaw}'`);
  }
  const statusRaw = asString(doc["status"], `${path}.status`);
  if (!isGateStatus(statusRaw) || statusRaw === "unmeasured") {
    throw new Error(`${path}.status: expected pass, fail, or pending`);
  }
  const checks: ReceiptCheck[] = [];
  for (const [index, rawCheck] of optionalArray(doc, "checks", path).entries()) {
    const check = asObject(rawCheck, `${path}.checks[${index}]`);
    const checkStatus = asString(check["status"], `${path}.checks[${index}].status`);
    if (!isGateStatus(checkStatus)) {
      throw new Error(`${path}.checks[${index}].status: unknown status '${checkStatus}'`);
    }
    checks.push({
      id: asString(check["id"], `${path}.checks[${index}].id`),
      status: checkStatus,
      detail: optionalString(check, "detail", ""),
    });
  }
  const counts = parseOptionalCounts(doc, path);
  if (counts !== null) {
    const sum = counts.passed + counts.failed + counts.errors + counts.skipped + counts.unrun + counts.manual;
    if (sum !== counts.total) {
      throw new Error(`${path}.counts: sum (${sum}) != total (${counts.total})`);
    }
  }
  if (statusRaw === "pass" && checks.some((check) => check.status === "fail")) {
    throw new Error(`${path}: status pass contradicts a failed check`);
  }
  if (
    statusRaw === "pass" &&
    counts !== null &&
    (counts.failed > 0 || counts.errors > 0 || counts.skipped > 0 || counts.unrun > 0 || counts.manual > 0)
  ) {
    throw new Error(`${path}: status pass contradicts non-passing or skipped counts`);
  }
  const failures: FailureCandidate[] = [];
  for (const [index, rawFailure] of optionalArray(doc, "failures", path).entries()) {
    const failure = asObject(rawFailure, `${path}.failures[${index}]`);
    failures.push({
      id: asString(failure["id"], `${path}.failures[${index}].id`),
      detail: optionalString(failure, "detail", ""),
      testsBlocked: optionalInt(failure, "testsBlocked", 1, `${path}.failures[${index}]`),
      sitesBlocked: optionalInt(failure, "sitesBlocked", 0, `${path}.failures[${index}]`),
      priority: optionalBoolean(failure, "priority", false),
      owner: optionalString(failure, "owner", "unassigned"),
    });
  }
  const hasUnrunCheck = checks.some(
    (check) =>
      (check.id === "full-tier-executed" || check.id === "full-suite-executed") &&
      check.status === "fail",
  );
  const hasUnrunFailure = failures.some(
    (failure) =>
      failure.id.endsWith("/unrun") || failure.id.includes("unmeasured-whole-corpus"),
  );
  const explicitUnrun = hasUnrunCheck && hasUnrunFailure;
  let computedStatus: GateStatus;
  if (explicitUnrun && counts !== null && counts.passed === 0) {
    computedStatus = "unrun";
  } else if (
    checks.some((check) => check.status === "fail") ||
    (counts !== null && (counts.failed > 0 || counts.errors > 0)) ||
    failures.length > 0
  ) {
    computedStatus = explicitUnrun ? "inconclusive" : "fail";
  } else if (
    (counts !== null && (counts.skipped > 0 || counts.unrun > 0 || counts.manual > 0)) ||
    checks.some(
      (check) =>
        check.status === "pending" ||
        check.status === "unmeasured" ||
        check.status === "inconclusive",
    ) ||
    statusRaw === "pending" ||
    statusRaw === "inconclusive"
  ) {
    computedStatus = "inconclusive";
  } else if (statusRaw === "unrun") {
    computedStatus = "unrun";
  } else {
    computedStatus = "pass";
  }
  const observation = baseObservation(
    path,
    hash,
    "moonshot-receipt",
    schema,
    gate,
    optionalString(doc, "title", gate),
    categoryRaw,
    computedStatus,
    optionalSha(doc, "engineSha", path),
    optionalString(doc, "recordedAt", optionalString(doc, "generatedAt", "")),
  );
  observation.counts = counts;
  observation.executed =
    counts === null ? null : explicitUnrun && counts.passed === 0 ? 0 : counts.passed + counts.failed + counts.errors;
  observation.explicitUnrun = explicitUnrun;
  observation.checks = checks;
  observation.failures = failures;
  const numbers: DataPoint[] = [];
  for (const [index, rawPoint] of optionalArray(doc, "numbers", path).entries()) {
    numbers.push(parseNumberPoint(asObject(rawPoint, `${path}.numbers[${index}]`), `${path}.numbers[${index}]`));
  }
  observation.numbers = numbers;
  observation.baselinePath = optionalString(doc, "baselinePath", "");
  const failedCount = failures.reduce((sum, failure) => sum + failure.testsBlocked, 0);
  observation.summary =
    counts !== null
      ? explicitUnrun
        ? `${countSummary(counts)} (legacy receipt recorded unrun items in failed)`
        : countSummary(counts)
      : optionalString(doc, "summary", `${computedStatus}${failedCount > 0 ? `, ${failedCount} blocked tests` : ""}`);
  return [observation];
}

function parseWptRowsClassifier(doc: JsonObject): boolean {
  const suite = doc["suite"];
  const totals = doc["totals"];
  if (suite === undefined || totals === undefined || totals === null) return false;
  if (tagOf(suite) !== "[object String]") return false;
  if (!asString(suite, "suite").startsWith("wpt/")) return false;
  if (tagOf(totals) !== "[object Object]") return false;
  const totalsObj = asObject(totals, "totals");
  return totalsObj["pass"] !== undefined && totalsObj["fail"] !== undefined && totalsObj["measured"] !== undefined;
}

function parseV2Receipt(path: string, hash: string, doc: JsonObject): ReceiptObservation[] {
  const receipt = parseReceiptV2(doc, path);
  const c = receipt.counts;
  const aaInconclusive =
    receipt.aa !== null &&
    (receipt.aa.ciLow === null ||
      receipt.aa.ciHigh === null ||
      receipt.aa.ciLow < 0.98 ||
      receipt.aa.ciHigh > 1.02);
  const estimateInconclusive =
    receipt.estimate !== null &&
    receipt.estimate.ciLow !== null &&
    receipt.estimate.ciHigh !== null &&
    receipt.estimate.ciLow <= 1.0 &&
    receipt.estimate.ciHigh >= 1.0;
  const status: GateStatus =
    c.fail > 0 || c.error > 0 || c.timeout > 0 || c.crash > 0
      ? "fail"
      : c.total === 0 || c.executed === 0 || c.unrun === c.total
        ? "unrun"
        : receipt.selection.kind !== "full" ||
            c.skip > 0 ||
            c.unrun > 0 ||
            c.manual > 0 ||
            aaInconclusive ||
            estimateInconclusive
          ? "inconclusive"
          : "pass";
  const category: GateCategory = receipt.gate.startsWith("ci/")
    ? "ci"
    : receipt.gate.startsWith("perf")
      ? "performance"
      : receipt.gate.startsWith("compat-lab/") || receipt.gate.startsWith("native-journeys/")
        ? "benchmark"
        : "conformance";
  const observation = baseObservation(
    path,
    hash,
    "receipt-v2",
    RECEIPT_V2_SCHEMA,
    receipt.gate,
    receipt.gate,
    category,
    status,
    receipt.engineSha,
    receipt.endedAt,
  );
  observation.counts = {
    passed: c.pass,
    failed: c.fail + c.timeout + c.crash,
    errors: c.error,
    skipped: c.skip,
    unrun: c.unrun,
    manual: c.manual,
    total: c.total,
  };
  observation.executed = c.executed;
  observation.selectionKind = receipt.selection.kind;
  observation.aaInconclusive = aaInconclusive;
  observation.estimateInconclusive = estimateInconclusive;
  observation.summary = countSummary(observation.counts);
  return [observation];
}

// A receipt may stamp its own gate id for a measurement the scoreboard
// already tracks as a static gate. Normalizing here lets the newer receipt
// feed that gate (observation preference still applies) instead of standing
// beside it as a duplicate row: TRUTH-05's `conformance/wpt-full-suite`
// receipt is the whole-corpus WPT measurement behind `wpt/full-corpus`.
const GATE_ID_ALIASES = new Map<string, string>([
  ["conformance/wpt-full-suite", "wpt/full-corpus"],
]);

function normalizeGateAliases(observations: ReceiptObservation[]): ReceiptObservation[] {
  for (const observation of observations) {
    const alias = GATE_ID_ALIASES.get(observation.gateId);
    if (alias !== undefined) {
      observation.gateId = alias;
    }
  }
  return observations;
}

export function parseReceiptText(path: string, text: string): ReceiptObservation[] {
  return normalizeGateAliases(classifyReceiptText(path, text));
}

function classifyReceiptText(path: string, text: string): ReceiptObservation[] {
  let parsed: JsonValue;
  try {
    parsed = parseJsonValue(text, path);
  } catch (error) {
    const message = error instanceof Error ? error.message : "invalid JSON";
    throw new Error(`${path}: ${message}`, { cause: error });
  }
  if (tagOf(parsed) !== "[object Object]") {
    return [];
  }
  const doc = asObject(parsed, path);
  const hash = sha256Text(text);
  const schemaValue = doc["schema"];
  const schema = schemaValue === undefined || schemaValue === null ? "" : tagOf(schemaValue) === "[object String]" ? asString(schemaValue, `${path}.schema`) : "";
  if (schema === "aux-engine-wpt-reftest/1") return parseReftest(path, hash, doc);
  if (schema === RECEIPT_V2_SCHEMA) return parseV2Receipt(path, hash, doc);
  if (schema === RECEIPT_SCHEMA) return parseMoonshotReceipt(path, hash, doc);
  if (schema === VERIFY_RECEIPT_SCHEMA) return parseVerifyReceipt(path, hash, doc);
  if (doc["tiers"] !== undefined && doc["case_results"] !== undefined) {
    return parseTest262(path, hash, doc);
  }
  if (schema === "aux-engine/wpt-idlharness/2") return parseIdlharness(path, hash, doc);
  if (schema === "aux-engine/compat-lab-report@1") return parseCompat(path, hash, doc);
  if (schema === "aux-engine/native-journey-report@1" || schema === "aux-engine/native-journey-report@2") {
    return parseNativeJourney(path, hash, doc);
  }
  if (schema === "aux-engine/interaction-fixtures-report@1") {
    return parseInteractionFixtures(path, hash, doc);
  }
  if (schema === "aux-engine-perf-lab/1") return parsePerfLab(path, hash, doc);
  if (schema === "aux-engine/preview-perf-rss-report@1") return parsePerfRss(path, hash, doc);
  if (schema === "aux-engine-render-metrics/1") return [];
  if (schema === "aux-engine/research-preview-checklist@1") return [];
  const harnessValue = doc["harness"];
  const harness = harnessValue !== undefined && harnessValue !== null && tagOf(harnessValue) === "[object String]" ? asString(harnessValue, `${path}.harness`) : "";
  if (harness === "aux-engine/wpt-dom-testharness") return parseWptDom(path, hash, doc);
  const totals = doc["totals"];
  if (totals !== undefined && totals !== null && tagOf(totals) === "[object Object]") {
    const totalsObj = asObject(totals, `${path}.totals`);
    if (totalsObj["subtests"] !== undefined && doc["tests"] !== undefined) {
      return parseWptDom(path, hash, doc);
    }
  }
  if (parseWptRowsClassifier(doc)) return parseWptRows(path, hash, doc);
  return [];
}

function walkFiles(root: string, current: string, files: string[]): void {
  if (!existsSync(current)) return;
  const entries = readdirSync(current, { withFileTypes: true }).toSorted((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    const full = join(current, entry.name);
    if (entry.isDirectory()) {
      walkFiles(root, full, files);
    } else if (entry.isFile()) {
      const rel = relative(root, full).replaceAll("\\", "/");
      if (rel.endsWith(".json") || VERIFY_LOG_PATTERN.test(entry.name)) {
        files.push(rel);
      }
    }
  }
}

function readBaseFile(repoRoot: string, baseRef: string, path: string): string | null {
  if (baseRef.length === 0) return null;
  const result = spawnSync("git", ["-C", repoRoot, "show", `${baseRef}:${path}`], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (result.status !== 0) return null;
  return result.stdout;
}

function parseByRelativePath(repoRoot: string, path: string, baseRef: string): ReceiptObservation[] {
  const baseText = readBaseFile(repoRoot, baseRef, path);
  if (baseText !== null) {
    return parseReceiptText(path, baseText);
  }
  const full = join(repoRoot, path);
  if (!existsSync(full)) return [];
  const text = readFileSync(full, "utf8");
  if (path.endsWith(".json")) return parseReceiptText(path, text);
  if (VERIFY_LOG_PATTERN.test(path.split("/").pop() ?? path)) return parseVerifyLog(text, path, sha256Text(text));
  return [];
}

export function loadScoreboardInputs(options: LoadOptions): LoadedInputs {
  const evidenceRoot = join(options.repoRoot, "evidence");
  const relativeFiles: string[] = [];
  walkFiles(options.repoRoot, evidenceRoot, relativeFiles);
  const sortedFiles = relativeFiles.toSorted();
  const observations: ReceiptObservation[] = [];
  const parseErrors: string[] = [];
  for (const rel of sortedFiles) {
    const full = join(options.repoRoot, rel);
    let text: string;
    try {
      text = readFileSync(full, "utf8");
    } catch (error) {
      const message = error instanceof Error ? error.message : "read failed";
      parseErrors.push(`${rel}: ${message}`);
      continue;
    }
    try {
      if (rel.endsWith(".json")) {
        observations.push(...parseReceiptText(rel, text));
      } else if (VERIFY_LOG_PATTERN.test(rel.split("/").pop() ?? rel)) {
        observations.push(...parseVerifyLog(text, rel, sha256Text(text)));
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      parseErrors.push(`${rel}: ${message}`);
    }
  }
  const baselinePathSet = new Set<string>();
  for (const rel of sortedFiles) {
    if (isBaselineEvidencePath(rel)) baselinePathSet.add(rel);
  }
  for (const observation of observations) {
    if (observation.baselinePath.length > 0) baselinePathSet.add(observation.baselinePath);
  }
  const baselinePaths = [...baselinePathSet].toSorted();
  const baselineByPath = new Map<string, ReceiptObservation[]>();
  const currentByPath = new Map<string, ReceiptObservation[]>();
  for (const observation of observations) {
    const list = currentByPath.get(observation.path) ?? [];
    list.push(observation);
    currentByPath.set(observation.path, list);
    if (isBaselineEvidencePath(observation.path)) {
      const baselineList = baselineByPath.get(observation.path) ?? [];
      baselineList.push(observation);
      baselineByPath.set(observation.path, baselineList);
    }
  }
  for (const baselinePath of baselinePaths) {
    if (baselineByPath.has(baselinePath)) continue;
    try {
      const parsed = parseByRelativePath(options.repoRoot, baselinePath, options.baseRef);
      if (parsed.length > 0) baselineByPath.set(baselinePath, parsed);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      parseErrors.push(`${baselinePath}: ${message}`);
    }
  }
  // With a base revision, baseline receipts come from the base tree even when
  // the working tree edits the same path; this prevents a regression from
  // hiding behind an edited baseline.
  if (options.baseRef.length > 0) {
    for (const baselinePath of baselinePaths) {
      let baseText: string | null = null;
      try {
        baseText = readBaseFile(options.repoRoot, options.baseRef, baselinePath);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        parseErrors.push(`${baselinePath}: ${message}`);
      }
      if (baseText === null) continue;
      try {
        const parsed = baselinePath.endsWith(".json")
          ? parseReceiptText(baselinePath, baseText)
          : [];
        if (parsed.length > 0) baselineByPath.set(baselinePath, parsed);
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        parseErrors.push(`${baselinePath}: ${message}`);
      }
    }
  }
  const baselineObservations: ReceiptObservation[] = [];
  for (const path of baselinePaths) {
    const list = baselineByPath.get(path);
    if (list === undefined) continue;
    baselineObservations.push(...list);
  }
  return { repoRoot: options.repoRoot, observations, baselineObservations, baselinePaths, parseErrors };
}
