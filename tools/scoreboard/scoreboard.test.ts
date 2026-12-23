// Tests for the deterministic Moonshot 05 scoreboard, status generation,
// regression blocking, and failure ranking.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";

import { asObject, parseJsonValue, type JsonObject } from "../compat/json-schema.ts";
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

test("aggregates pass, fail, unrun, stale, inconclusive, and unmeasured gate states without claiming unrun gates", () => {
  const root = makeRepo();
  writeJson(root, "evidence/conformance/pass.receipt.json", makeV2Receipt({ gate: "custom/pass" }));
  writeJson(root, "evidence/moonshot05/legacy-pass.json", m05Receipt("custom/legacy-pass", "pass", TIP_A, {
    counts: { passed: 10, failed: 0, errors: 0, skipped: 0, total: 10 },
  }));
  writeJson(root, "evidence/moonshot05/fail.json", m05Receipt("custom/fail", "fail", TIP_A, {
    counts: { passed: 8, failed: 2, errors: 0, skipped: 0, total: 10 },
    failures: [{ id: "f1", detail: "two tests fail", testsBlocked: 2, sitesBlocked: 0 }],
  }));
  writeJson(root, "evidence/moonshot05/pending.json", m05Receipt("custom/pending", "pending", TIP_A));
  writeJson(root, "evidence/conformance/wpt-full.receipt.json", makeV2Receipt({ gate: "wpt/full-corpus" }));
  writeJson(root, "evidence/conformance/tier0.receipt.json", makeV2Receipt({ gate: "test262/full/tier0-interpreter" }));
  writeJson(root, "evidence/moonshot05/tier2.json", m05Receipt("test262/full/tier2-fast-optimizing-jit", "fail", TIP_A, {
    counts: { passed: 9, failed: 1, errors: 0, skipped: 0, total: 10 },
  }));

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(gateById(dashboard, "custom/pass").status, "pass");
  assert.equal(gateById(dashboard, "custom/legacy-pass").status, "stale");
  assert.equal(gateById(dashboard, "custom/fail").status, "fail");
  assert.equal(gateById(dashboard, "custom/pending").status, "inconclusive");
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
    case_results: {
      "a.js": { "tier0-interpreter": "interpreted", "tier1-baseline-jit": "deoptimized", "tier2-fast-optimizing-jit": "emitted" },
      "b.js": { "tier0-interpreter": "interpreted", "tier1-baseline-jit": "deoptimized", "tier2-fast-optimizing-jit": "emitted" },
      "c.js": { "tier0-interpreter": "interpreted", "tier1-baseline-jit": "unavailable", "tier2-fast-optimizing-jit": "unavailable" },
    },
  });
  const dashboard = loadAndBuild(root, TIP_A);
  const tier0 = gateById(dashboard, "test262/subset/test262-smoke/tier0-interpreter");
  const tier1 = gateById(dashboard, "test262/subset/test262-smoke/tier1-baseline-jit");
  const tier2 = gateById(dashboard, "test262/subset/test262-smoke/tier2-fast-optimizing-jit");
  assert.equal(tier0.status, "stale");
  assert.equal(tier0.reconciliationErrors.length, 0);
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
  writeJson(root, "evidence/conformance/match.receipt.json", makeV2Receipt({ gate: "custom/match" }));
  writeJson(root, "evidence/conformance/mismatch.receipt.json", makeV2Receipt({ gate: "custom/mismatch", engineSha: TIP_B }));
  writeJson(root, "evidence/moonshot05/missing.json", m05Receipt("custom/missing", "pass", null));

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(dashboard.engineTipSha, TIP_A);
  const match = gateById(dashboard, "custom/match");
  assert.equal(match.tipMatch, "match");
  assert.equal(match.verification, "verified");
  assert.equal(match.status, "pass");
  assert.equal(match.receiptEngineSha, TIP_A);
  const mismatch = gateById(dashboard, "custom/mismatch");
  assert.equal(mismatch.tipMatch, "mismatch");
  assert.equal(mismatch.verification, "mismatched");
  assert.equal(mismatch.status, "stale");
  assert.equal(mismatch.receiptEngineSha, TIP_B);
  assert.equal(mismatch.engineTipSha, TIP_A);
  const missing = gateById(dashboard, "custom/missing");
  assert.equal(missing.tipMatch, "missing");
  assert.equal(missing.verification, "stale");
  assert.equal(missing.status, "stale");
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

function makeV2Receipt(overrides: JsonObject = {}): JsonObject {
  const fixturePath = resolve(
    repoRoot,
    "tools/testing/fixtures/evidence/receipt-v2/golden-valid-conformance.json",
  );
  const base = asObject(parseJsonValue(readFileSync(fixturePath, "utf8"), fixturePath), fixturePath);
  return { ...base, engineSha: TIP_A, ...overrides };
}

test("a conformance/wpt-full-suite receipt feeds the wpt/full-corpus gate and outranks the legacy receipt", () => {
  const root = makeRepo();
  writeJson(root, "evidence/moonshot05/receipts/conformance-wpt-full-corpus.json", m05Receipt("wpt/full-corpus", "fail", TIP_B, {
    counts: { passed: 5, failed: 134270, errors: 0, skipped: 0, total: 134275 },
    checks: [{ id: "full-suite-executed", status: "fail", detail: "legacy" }],
    failures: [{ id: "wpt/unmeasured-whole-corpus", detail: "legacy unrun", testsBlocked: 134270, sitesBlocked: 0 }],
  }));
  writeJson(root, "evidence/conformance/wpt-full-suite.receipt.json", makeV2Receipt({
    gate: "conformance/wpt-full-suite",
    counts: { pass: 19234, fail: 32012, error: 3568, timeout: 148, crash: 1, skip: 0, unrun: 76265, manual: 3047, executed: 54963, total: 134275 },
    selection: { kind: "full", expression: null, inventoryCount: 134275 },
  }));

  const dashboard = loadAndBuild(root, TIP_A);
  const gate = gateById(dashboard, "wpt/full-corpus");
  assert.equal(gate.status, "fail");
  assert.equal(gate.receiptPath, "evidence/conformance/wpt-full-suite.receipt.json");
  assert.equal(gate.counts?.passed, 19234);
  // The receipt's own gate id no longer appears as a duplicate gate.
  assert.equal(dashboard.gates.find((item) => item.id === "conformance/wpt-full-suite"), undefined);
});

test("TRUTH-02: rejects today's merged tier-0 and tier-2 Test262 files", () => {
  const tier0Path = resolve(repoRoot, "evidence/test262-full-2026-12-19.json");
  const tier2Path = resolve(repoRoot, "evidence/test262-full-2026-12-19-tier2.json");
  const root = makeRepo();
  writeText(root, "evidence/test262-full-2026-12-19.json", readFileSync(tier0Path, "utf8"));
  writeText(root, "evidence/test262-full-2026-12-19-tier2.json", readFileSync(tier2Path, "utf8"));

  const dashboard = loadAndBuild(root, TIP_A);
  const tier0 = gateById(dashboard, "test262/full/tier0-interpreter");
  const tier2 = gateById(dashboard, "test262/full/tier2-fast-optimizing-jit");

  assert.notEqual(tier0.status, "pass");
  assert.equal(tier0.verification, "rejected");
  assert.ok(tier0.reconciliationErrors.length > 0, "tier-0 must report reconciliation errors");
  assert.ok(
    tier0.reconciliationErrors.some((msg) => msg.includes("interpreted")),
    `expected interpreted mismatch, got: ${tier0.reconciliationErrors.join("; ")}`,
  );
  assert.ok(
    tier0.reconciliationErrors.some((msg) => msg.includes("completion")),
    `expected completion diagnostic mismatch, got: ${tier0.reconciliationErrors.join("; ")}`,
  );

  assert.notEqual(tier2.status, "pass");
  assert.equal(tier2.verification, "rejected");
  assert.ok(tier2.reconciliationErrors.length > 0, "tier-2 must report reconciliation errors");
  assert.ok(
    tier2.reconciliationErrors.some((msg) => msg.includes("completion") || msg.includes("passed")),
    `expected tier-2 mismatch, got: ${tier2.reconciliationErrors.join("; ")}`,
  );
});

test("TRUTH-02: rejects skip-pass, subset-pass, and unstamped receipts", () => {
  const root = makeRepo();
  writeJson(
    root,
    "evidence/conformance/skip-v2.receipt.json",
    makeV2Receipt({
      gate: "custom/skip-v2",
      counts: {
        total: 10,
        executed: 9,
        pass: 9,
        fail: 0,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 1,
        unrun: 0,
        manual: 0,
      },
      selection: { kind: "full", expression: null, inventoryCount: 10 },
    }),
  );
  writeJson(
    root,
    "evidence/conformance/subset-v2.receipt.json",
    makeV2Receipt({
      gate: "custom/subset-v2",
      counts: {
        total: 5,
        executed: 5,
        pass: 5,
        fail: 0,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 0,
        unrun: 0,
        manual: 0,
      },
      selection: { kind: "subset", expression: "css-color", inventoryCount: 10 },
    }),
  );
  const skipReftest = reftestDoc(2, 0, { skipped: 1 });
  const skipTests = asObject(skipReftest, "skipReftest")["tests"];
  if (Array.isArray(skipTests)) {
    skipTests.push({ name: "skipped-0.html", status: "skip" });
  }
  writeJson(
    root,
    "evidence/reftests/css-color.json",
    skipReftest,
  );
  writeJson(
    root,
    "evidence/reftests/css-unstamped.json",
    reftestDoc(2, 0, { suite: "css-unstamped" }),
  );
  writeJson(
    root,
    "evidence/moonshot05/skip-pass-m05.json",
    m05Receipt("custom/skip-pass-m05", "pass", TIP_A, {
      counts: { passed: 9, failed: 0, errors: 0, skipped: 1, total: 10 },
    }),
  );

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(gateById(dashboard, "custom/skip-v2").status, "inconclusive");
  assert.equal(gateById(dashboard, "custom/subset-v2").status, "inconclusive");
  assert.equal(gateById(dashboard, "reftest/css-color").status, "inconclusive");
  const unstamped = gateById(dashboard, "reftest/css-unstamped");
  assert.equal(unstamped.status, "stale");
  assert.equal(unstamped.tipMatch, "missing");
  assert.ok(
    dashboard.parseErrors.some((msg) => msg.includes("skip-pass-m05.json")),
    "moonshot05 pass receipt with skipped > 0 must be rejected",
  );
});

test("TRUTH-02: picks newest by time (never pass count) and distinguishes unrun, stale, inconclusive", () => {
  const root = makeRepo();
  writeJson(
    root,
    "evidence/conformance/older-higher-pass.receipt.json",
    makeV2Receipt({
      gate: "custom/newest-wins",
      startedAt: "2026-12-20T00:00:00Z",
      endedAt: "2026-12-20T00:01:00Z",
      counts: {
        total: 10,
        executed: 10,
        pass: 10,
        fail: 0,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 0,
        unrun: 0,
        manual: 0,
      },
      selection: { kind: "full", expression: null, inventoryCount: 10 },
    }),
  );
  writeJson(
    root,
    "evidence/conformance/newer-lower-pass.receipt.json",
    makeV2Receipt({
      gate: "custom/newest-wins",
      startedAt: "2026-12-21T00:00:00Z",
      endedAt: "2026-12-21T00:01:00Z",
      counts: {
        total: 10,
        executed: 10,
        pass: 6,
        fail: 4,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 0,
        unrun: 0,
        manual: 0,
      },
      selection: { kind: "full", expression: null, inventoryCount: 10 },
    }),
  );
  writeJson(
    root,
    "evidence/conformance/unrun.receipt.json",
    makeV2Receipt({
      gate: "custom/unrun",
      counts: {
        total: 10,
        executed: 0,
        pass: 0,
        fail: 0,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 0,
        unrun: 10,
        manual: 0,
      },
      selection: { kind: "full", expression: null, inventoryCount: 10 },
    }),
  );
  writeJson(
    root,
    "evidence/conformance/stale-sha.receipt.json",
    makeV2Receipt({
      gate: "custom/stale",
      engineSha: TIP_B,
    }),
  );
  writeJson(
    root,
    "evidence/conformance/bad-aa.receipt.json",
    makeV2Receipt({
      gate: "custom/bad-aa",
      aa: { ciLow: 0.96, ciHigh: 1.04 },
    }),
  );
  writeJson(
    root,
    "evidence/conformance/frame-no-neg-control.receipt.json",
    makeV2Receipt({
      gate: "perf/frame-pacing",
    }),
  );
  writeJson(
    root,
    "evidence/conformance/mem-no-neg-control.receipt.json",
    makeV2Receipt({
      gate: "perf/memory-energy",
    }),
  );
  writeJson(
    root,
    "evidence/moonshot05/receipts/conformance-test262-full-tier1-baseline-jit.json",
    asObject(
      parseJsonValue(
        readFileSync(
          resolve(repoRoot, "evidence/moonshot05/receipts/conformance-test262-full-tier1-baseline-jit.json"),
          "utf8",
        ),
        "tier1-receipt",
      ),
      "tier1-receipt",
    ),
  );

  const dashboard = loadAndBuild(root, TIP_A);
  assert.equal(gateById(dashboard, "custom/newest-wins").status, "fail");
  assert.equal(gateById(dashboard, "custom/unrun").status, "unrun");
  assert.equal(gateById(dashboard, "custom/stale").status, "stale");
  assert.equal(gateById(dashboard, "custom/bad-aa").status, "inconclusive");
  assert.equal(gateById(dashboard, "perf/frame-pacing").status, "unmeasured");
  assert.equal(gateById(dashboard, "perf/memory-energy").status, "unmeasured");
  assert.equal(gateById(dashboard, "test262/full/tier1-baseline-jit").status, "unrun");
  assert.ok(dashboard.summary.gateCounts.unrun >= 2);
  assert.ok(dashboard.summary.gateCounts.stale >= 1);
  assert.ok(dashboard.summary.gateCounts.inconclusive >= 1);
});

test("TRUTH-02: ancestor commit with no changes in declared input paths stays pass", () => {
  const root = makeRepo();
  writeText(root, "crates/ae-demo/src/lib.rs", "pub fn demo() {}\n");
  writeText(root, "docs/unrelated.md", "hello\n");
  assert.equal(spawnSync("git", ["init"], { cwd: root, encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "config", "user.name", "robzilla1738"], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "config", "user.email", "135086771+robzilla1738@users.noreply.github.com"], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "add", "."], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "commit", "-m", "base"], { encoding: "utf8" }).status, 0);
  const baseSha = spawnSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" }).stdout.trim();

  writeText(root, "docs/unrelated.md", "world\n");
  assert.equal(spawnSync("git", ["-C", root, "add", "."], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "commit", "-m", "unrelated"], { encoding: "utf8" }).status, 0);
  const tipAfterUnrelated = spawnSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" }).stdout.trim();

  writeJson(
    root,
    "evidence/conformance/parser.receipt.json",
    makeV2Receipt({ gate: "spec/parser-suites", engineSha: baseSha }),
  );
  const cleanDash = loadAndBuild(root, tipAfterUnrelated);
  const cleanGate = gateById(cleanDash, "spec/parser-suites");
  assert.equal(cleanGate.status, "pass");
  assert.equal(cleanGate.tipMatch, "ancestor-clean");

  writeText(root, "crates/ae-html/src/lib.rs", "// changed parser input\n");
  assert.equal(spawnSync("git", ["-C", root, "add", "."], { encoding: "utf8" }).status, 0);
  assert.equal(spawnSync("git", ["-C", root, "commit", "-m", "touch parser"], { encoding: "utf8" }).status, 0);
  const tipAfterInput = spawnSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" }).stdout.trim();

  const dirtyDash = loadAndBuild(root, tipAfterInput);
  const dirtyGate = gateById(dirtyDash, "spec/parser-suites");
  assert.equal(dirtyGate.status, "stale");
  assert.equal(dirtyGate.tipMatch, "mismatch");
});

test("TRUTH-02: defines one gate for every SPEC section 1 row and updates STATUS template wording", () => {
  const root = makeRepo();
  const dashboard = loadAndBuild(root, TIP_A);
  const specRows = dashboard.gates
    .filter((gate) => gate.specRow !== null)
    .map((gate) => gate.specRow);
  assert.equal(specRows.length, 17, `expected 17 SPEC §1 rows, got ${specRows.length}: ${specRows.join(", ")}`);
  for (const label of [
    "WPT overall",
    "WPT per directory",
    "Interop & Baseline",
    "Test262",
    "Spec parser suites",
    "Speedometer 3.x",
    "JetStream 3",
    "MotionMark 1.3",
    "WebGPU & Wasm bench",
    "Frame pacing",
    "Input & startup latency",
    "Page load",
    "Memory & energy",
    "Security",
    "Accessibility",
    "Extensions",
    "Agent-native loop",
  ]) {
    assert.ok(specRows.includes(label), `missing SPEC §1 row '${label}'`);
  }
  assert.match(templateSource, /unrun/iu);
  assert.match(templateSource, /skip/iu);
  assert.match(templateSource, /merge/iu);
  const status = renderStatus(dashboard, templateSource);
  assert.ok(status.includes("SPEC.md §1") || status.includes("North-Star"));
});
