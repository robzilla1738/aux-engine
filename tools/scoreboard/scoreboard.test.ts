// Tests for the deterministic Moonshot 05 scoreboard, status generation,
// regression blocking, and failure ranking.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";

import type { JsonObject } from "../compat/json-schema.ts";
import { buildDashboardAndStatus, checkResult, type CliOptions } from "./cli.ts";
import { buildScoreboard } from "./engine.ts";
import {
  RECEIPT_SCHEMA,
  VERIFY_RECEIPT_SCHEMA,
  type LoadedInputs,
  type ScoreboardDashboard,
} from "./model.ts";
import { loadScoreboardInputs } from "./receipts.ts";
import { renderStatus, REQUIRED_TEMPLATE_TOKENS } from "./status.ts";

const repoRoot = resolve(import.meta.dirname, "../..");
const templateSource = readFileSync(resolve(repoRoot, "docs/STATUS.template.md"), "utf8");
const TIP_A = "a".repeat(40);
const TIP_B = "b".repeat(40);

function makeRepo(): string {
  return mkdtempSync(join(tmpdir(), "aux-scoreboard-"));
}

function writeText(root: string, rel: string, content: string): void {
  const full = join(root, rel);
  mkdirSync(dirname(full), { recursive: true });
  writeFileSync(full, content, "utf8");
}

function writeJson(root: string, rel: string, doc: JsonObject): void {
  writeText(root, rel, `${JSON.stringify(doc, null, 2)}\n`);
}

function writeTemplate(root: string): void {
  writeText(root, "docs/STATUS.template.md", templateSource);
}

function reftestDoc(passed: number, threshold: number, extra: JsonObject = {}): JsonObject {
  const tests: JsonObject[] = [];
  for (let index = 0; index < passed; index++) {
    tests.push({
      name: `case-${index}.html`,
      status: "pass",
      threshold,
      pixel_budget: 0,
      differing_pixels: 0,
      max_channel_delta: 0,
      actual_non_background_pixels: 100,
      expected_non_background_pixels: 100,
      artifact_hashes: { actual: "a".repeat(64), expected: "a".repeat(64) },
      actual_scripts_executed: 0,
      expected_scripts_executed: 0,
      actual_script_errors: 0,
      expected_script_errors: 0,
      actual_unsupported_svg_elements: 0,
      expected_unsupported_svg_elements: 0,
      actual_size: "10x10",
      expected_size: "10x10",
    });
  }
  return {
    schema: "aux-engine-wpt-reftest/1",
    suite: "css-color",
    passed,
    failed: 0,
    errors: 0,
    skipped: 0,
    policy: { background: "#ffffff", channel_threshold: 0, pixel_budget: 0 },
    viewport: { width: 10, height: 10 },
    tests,
    ...extra,
  };
}

function m05Receipt(
  gate: string,
  status: string,
  engineSha: string | null,
  extra: JsonObject = {},
): JsonObject {
  const doc: JsonObject = {
    schema: RECEIPT_SCHEMA,
    gate,
    title: `Synthetic gate ${gate}`,
    status,
    ...extra,
  };
  if (engineSha !== null) doc.engineSha = engineSha;
  return doc;
}

function loadAndBuild(root: string, tipSha: string, baselineRef = ""): ScoreboardDashboard {
  const loaded: LoadedInputs = loadScoreboardInputs({ repoRoot: root, tipSha, baseRef: baselineRef });
  return buildScoreboard({
    loaded,
    tipSha,
    tipSource: "test",
    baselineRef,
  });
}

function checkOptions(root: string, tipSha: string, extra: Partial<CliOptions> = {}): CliOptions {
  return {
    command: "check",
    root,
    tipSha,
    tipSource: "test",
    out: "",
    status: "docs/STATUS.md",
    template: "docs/STATUS.template.md",
    baselineRef: "",
    writeStatus: false,
    checkStatus: true,
    ...extra,
  };
}

function gateById(dashboard: ScoreboardDashboard, id: string) {
  const gate = dashboard.gates.find((item) => item.id === id);
  assert.ok(gate, `expected gate ${id}`);
  return gate;
}

test("aggregates pass, fail, pending, and unmeasured gate states without claiming unrun gates", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/pass.json", m05Receipt("custom/pass", "pass", TIP_A, {
    counts: { passed: 10, failed: 0, errors: 0, skipped: 0, total: 10 },
  }));
  writeJson(root, "evidence/moonshot05/fail.json", m05Receipt("custom/fail", "fail", TIP_A, {
    counts: { passed: 8, failed: 2, errors: 0, skipped: 0, total: 10 },
    failures: [{ id: "f1", detail: "two tests fail", testsBlocked: 2, sitesBlocked: 0 }],
  }));
  writeJson(root, "evidence/moonshot05/pending.json", m05Receipt("custom/pending", "pending", TIP_A));
  writeJson(root, "evidence/moonshot05/wpt-full.json", m05Receipt("wpt/full-corpus", "pass", TIP_A));
  writeJson(root, "evidence/moonshot05/tier0.json", m05Receipt("test262/full/tier0-interpreter", "pass", TIP_A));
  writeJson(root, "evidence/moonshot05/tier2.json", m05Receipt("test262/full/tier2-fast-optimizing-jit", "fail", TIP_A));

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(gateById(dashboard, "custom/pass").status, "pass");
  assert.equal(gateById(dashboard, "custom/fail").status, "fail");
  assert.equal(gateById(dashboard, "custom/pending").status, "pending");
  assert.equal(gateById(dashboard, "ci/linux-arm64").status, "unmeasured");
  assert.equal(gateById(dashboard, "wpt/full-corpus").status, "pass");
  assert.equal(gateById(dashboard, "test262/full/tier1-baseline-jit").status, "unmeasured");
  assert.equal(gateById(dashboard, "test262/full/all-tiers").status, "fail");
  assert.match(gateById(dashboard, "test262/full/all-tiers").summary, /tier0-interpreter=pass/u);
  assert.match(gateById(dashboard, "test262/full/all-tiers").summary, /tier1-baseline-jit=unmeasured/u);
  assert.ok(dashboard.summary.gateCounts.unmeasured > 0);
});

test("Test262 receipts without an explicit failed field count every non-passing case as failed", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/test262-smoke.json", {
    schema: "aux-engine/conformance/test262-all-tiers/1",
    case_count: 3,
    tiers: {
      "tier0-interpreter": { passed: 3, total: 3 },
      "tier1-baseline-jit": { passed: 0, total: 3, deoptimized: 2, unavailable: 1 },
      "tier2-fast-optimizing-jit": { passed: 2, total: 3, unavailable: 1 },
    },
    case_results: {},
  });
  const dashboard = loadAndBuild(root, TIP_A);
  const tier0 = gateById(dashboard, "test262/subset/test262-smoke/tier0-interpreter");
  const tier1 = gateById(dashboard, "test262/subset/test262-smoke/tier1-baseline-jit");
  const tier2 = gateById(dashboard, "test262/subset/test262-smoke/tier2-fast-optimizing-jit");
  assert.equal(tier0.status, "pass");
  assert.equal(tier0.counts?.failed, 0);
  assert.equal(tier1.status, "fail");
  assert.equal(tier1.counts?.passed, 0);
  assert.equal(tier1.counts?.failed, 3);
  assert.equal(tier1.counts?.total, 3);
  assert.equal(tier2.status, "fail");
  assert.equal(tier2.counts?.failed, 1);
});

test("empty evidence leaves catalogued gates unmeasured, never passing", () => {
  const root = makeRepo();
  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(dashboard.summary.receiptCount, 0);
  assert.equal(dashboard.summary.gateCounts.pass, 0);
  assert.equal(dashboard.summary.gateCounts.fail, 0);
  assert.equal(dashboard.summary.gateCounts.unmeasured, dashboard.gates.length);
  for (const gate of dashboard.gates) {
    assert.equal(gate.status, "unmeasured");
    assert.equal(gate.tipMatch, "unmeasured");
    assert.equal(gate.verification, "missing");
    assert.equal(gate.receiptPath, null);
  }
  writeTemplate(root);
  const status = renderStatus(dashboard, templateSource);
  assert.ok(status.includes("unmeasured"));
  assert.ok(!status.includes("{{"));
});

test("missing and mismatched engine SHAs are explicit on the gate and in the dashboard tip", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/match.json", m05Receipt("custom/match", "pass", TIP_A));
  writeJson(root, "evidence/moonshot05/mismatch.json", m05Receipt("custom/mismatch", "pass", TIP_B));
  writeJson(root, "evidence/moonshot05/missing.json", m05Receipt("custom/missing", "pass", null));

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(dashboard.engineTipSha, TIP_A);
  const match = gateById(dashboard, "custom/match");
  assert.equal(match.tipMatch, "match");
  assert.equal(match.verification, "verified");
  assert.equal(match.receiptEngineSha, TIP_A);
  const mismatch = gateById(dashboard, "custom/mismatch");
  assert.equal(mismatch.tipMatch, "mismatch");
  assert.equal(mismatch.verification, "mismatched");
  assert.equal(mismatch.receiptEngineSha, TIP_B);
  assert.equal(mismatch.engineTipSha, TIP_A);
  const missing = gateById(dashboard, "custom/missing");
  assert.equal(missing.tipMatch, "missing");
  assert.equal(missing.verification, "missing");
  assert.equal(missing.receiptEngineSha, null);
  assert.equal(dashboard.summary.tipSummary.match, 1);
  assert.equal(dashboard.summary.tipSummary.mismatch, 1);
  assert.equal(dashboard.summary.tipSummary.missing, 1);
});

test("failure queue ranks every failure by blocked tests then blocked sites", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/failures.json", m05Receipt("custom/failures", "fail", TIP_A, {
    failures: [
      { id: "small-sites", detail: "1 test, 10 sites", testsBlocked: 1, sitesBlocked: 10 },
      { id: "big-tests", detail: "10 tests, 0 sites", testsBlocked: 10, sitesBlocked: 0 },
      { id: "tie-more-sites", detail: "5 tests, 3 sites", testsBlocked: 5, sitesBlocked: 3 },
      { id: "tie-fewer-sites", detail: "5 tests, 0 sites", testsBlocked: 5, sitesBlocked: 0 },
    ],
  }));
  const dashboard = loadAndBuild(root, TIP_A);
  assert.deepEqual(
    dashboard.failureQueue.map((failure) => failure.id),
    [
      "custom/failures::big-tests",
      "custom/failures::tie-more-sites",
      "custom/failures::tie-fewer-sites",
      "custom/failures::small-sites",
    ],
  );
  assert.deepEqual(
    dashboard.failureQueue.map((failure) => failure.rank),
    [1, 2, 3, 4],
  );
  assert.equal(dashboard.failureQueue[0]?.testsBlocked, 10);
  assert.equal(dashboard.failureQueue[0]?.sitesBlocked, 0);
});

test("regressions block check and block merge on passed loss, denominator shrink, and tolerance widening", () => {
  const root = makeRepo();
  writeTemplate(root);
  writeJson(root, "evidence/moonshot05/baseline.json", m05Receipt("custom/regression", "pass", TIP_A, {
    counts: { passed: 10, failed: 0, errors: 0, skipped: 0, total: 10 },
  }));
  writeJson(root, "evidence/moonshot05/current.json", m05Receipt("custom/regression", "pass", TIP_A, {
    baselinePath: "evidence/moonshot05/baseline.json",
    recordedAt: "2026-12-21T00:00:00Z",
    counts: { passed: 9, failed: 0, errors: 0, skipped: 0, total: 9 },
  }));
  const { dashboard, statusText } = buildDashboardAndStatus({
    root,
    tipSha: TIP_A,
    tipSource: "test",
    baselineRef: "",
    template: "docs/STATUS.template.md",
  });
  assert.deepEqual(
    dashboard.regressions.map((entry) => entry.kind).toSorted(),
    ["denominator-shrunk", "passed-decreased"],
  );
  writeText(root, "docs/STATUS.md", statusText);
  const blocked = checkResult(checkOptions(root, TIP_A));
  assert.equal(blocked.exitCode, 1);
  assert.equal(blocked.statusMatches, true);
  assert.equal(blocked.dashboard.regressions.length, 2);
});

test("reftest baseline comparison rejects tolerance widening and dropped cases from a base revision", () => {
  const root = makeRepo();
  writeJson(root, "evidence/reftests/css-color.json", reftestDoc(2, 0));
  const init = spawnSync("git", ["init"], { cwd: root, encoding: "utf8" });
  assert.equal(init.status, 0);
  assert.equal(spawnSync("git", ["-C", root, "config", "user.name", "robzilla1738"], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "config", "user.email", "135086771+robzilla1738@users.noreply.github.com"], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "add", "."], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "commit", "-m", "baseline"], { encoding: "utf8" }).status, 0);

  const current = reftestDoc(1, 1);
  current.passed = 1;
  writeJson(root, "evidence/reftests/css-color.json", current);
  const dashboard = loadAndBuild(root, TIP_A, "HEAD");
  const kinds = new Set(dashboard.regressions.map((entry) => entry.kind));
  assert.ok(kinds.has("denominator-shrunk"));
  assert.ok(kinds.has("passed-decreased"));
  assert.ok(kinds.has("missing-case"));
  assert.ok(kinds.has("tolerance-widened"));
});

test("a clean generated status passes check and stale status is rejected", () => {
  const root = makeRepo();
  writeTemplate(root);
  writeJson(root, "evidence/moonshot05/pass.json", m05Receipt("custom/pass", "pass", TIP_A));
  const { dashboard, statusText } = buildDashboardAndStatus({
    root,
    tipSha: TIP_A,
    tipSource: "test",
    baselineRef: "",
    template: "docs/STATUS.template.md",
  });
  assert.equal(dashboard.regressions.length, 0);
  writeText(root, "docs/STATUS.md", "stale status\n");
  const stale = checkResult(checkOptions(root, TIP_A));
  assert.equal(stale.exitCode, 1);
  assert.equal(stale.statusMatches, false);
  writeText(root, "docs/STATUS.md", statusText);
  const clean = checkResult(checkOptions(root, TIP_A));
  assert.equal(clean.exitCode, 0);
  assert.equal(clean.statusMatches, true);
});

test("generated status is deterministic and contains only rendered receipt data", () => {
  const root = makeRepo();
  writeTemplate(root);
  writeJson(root, "evidence/moonshot05/pass.json", m05Receipt("custom/deterministic", "pass", TIP_A, {
    counts: { passed: 7, failed: 0, errors: 0, skipped: 0, total: 7 },
  }));
  const first = buildDashboardAndStatus({
    root,
    tipSha: TIP_A,
    tipSource: "test",
    baselineRef: "",
    template: "docs/STATUS.template.md",
  });
  const second = buildDashboardAndStatus({
    root,
    tipSha: TIP_A,
    tipSource: "test",
    baselineRef: "",
    template: "docs/STATUS.template.md",
  });
  assert.equal(JSON.stringify(first.dashboard), JSON.stringify(second.dashboard));
  assert.equal(first.statusText, second.statusText);
  assert.ok(first.statusText.includes("7/7 passed"));
  assert.ok(!first.statusText.includes("{{"));
  assert.ok(!/\b4,971\b/u.test(first.statusText));
  for (const token of REQUIRED_TEMPLATE_TOKENS) {
    assert.ok(templateSource.includes(`{{${token}}}`), `template token ${token}`);
  }
});

test("malformed recognized receipts are reported instead of silently ignored", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/bad.json", m05Receipt("custom/bad", "pass", TIP_A, {
    checks: [{ id: "contradiction", status: "fail", detail: "failed check while claiming pass" }],
  }));
  writeJson(root, "evidence/moonshot05/bad-verify.json", {
    schema: VERIFY_RECEIPT_SCHEMA,
    platform: "linux-x86_64",
    exit: 0,
  });
  const dashboard = loadAndBuild(root, TIP_A);
  assert.ok(dashboard.parseErrors.length >= 1);
  assert.ok(dashboard.parseErrors.some((message) => message.includes("contradicts")));
});

test("committed docs/STATUS.md matches the generated scoreboard status", () => {
  const { dashboard, statusText } = buildDashboardAndStatus({
    root: repoRoot,
    tipSha: TIP_A,
    tipSource: "test",
    baselineRef: "",
    template: "docs/STATUS.template.md",
  });
  const committed = readFileSync(resolve(repoRoot, "docs/STATUS.md"), "utf8");
  assert.equal(committed, statusText);
  assert.ok(dashboard.metrics.conformance.length > 0);
  assert.ok(dashboard.metrics.benchmarks.length > 0);
  assert.ok(dashboard.metrics.pageLoad.length > 0);
  assert.ok(dashboard.metrics.performance.length > 0);
  assert.ok(dashboard.metrics.ci.length > 0);
  assert.ok(dashboard.gates.some((gate) => gate.id === "perf-lab/local"));
  assert.ok(dashboard.failureQueue.length > 0);
  for (let index = 1; index < dashboard.failureQueue.length; index++) {
    const previous = dashboard.failureQueue[index - 1];
    const current = dashboard.failureQueue[index];
    if (previous === undefined || current === undefined) continue;
    assert.ok(
      previous.testsBlocked > current.testsBlocked ||
        (previous.testsBlocked === current.testsBlocked && previous.sitesBlocked >= current.sitesBlocked),
    );
  }
  assert.doesNotMatch(templateSource, /\b\d{1,3}(,\d{3})+\b/u);
});

test("receipt v2 parses with computed status and legacy receipts remain parseable as stale", () => {
  const root = makeRepo();
  const fixturesDir = resolve(repoRoot, "tools/testing/fixtures/evidence/receipt-v2");
  writeText(
    root,
    "evidence/conformance/v2-pass.receipt.json",
    readFileSync(join(fixturesDir, "golden-valid-conformance.json"), "utf8"),
  );
  writeText(
    root,
    "evidence/conformance/v2-dirty.receipt.json",
    readFileSync(join(fixturesDir, "golden-invalid-dirty.json"), "utf8"),
  );
  writeJson(root, "evidence/reftests/css-color.json", reftestDoc(2, 0));

  const loaded = loadScoreboardInputs({ repoRoot: root, tipSha: TIP_A, baseRef: "" });
  const v2 = loaded.observations.find((obs) => obs.path.endsWith("v2-pass.receipt.json"));
  assert.ok(v2, "expected v2 receipt observation");
  assert.equal(v2.isReceiptV2, true);
  assert.equal(v2.stale, false);
  assert.equal(v2.status, "pass");
  const legacy = loaded.observations.find((obs) => obs.path.endsWith("css-color.json"));
  assert.ok(legacy, "expected legacy reftest observation");
  assert.equal(legacy.isReceiptV2, false);
  assert.equal(legacy.stale, true);
  assert.ok(loaded.parseErrors.some((msg) => msg.includes("v2-dirty.receipt.json")));
});
