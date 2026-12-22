// Golden-fixture and negative-control tests for the aux-engine/receipt/2 TS library.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

import { parseJsonValue } from "../compat/json-schema.ts";
import { countSiteResults } from "../compat/live-lab.ts";
import type { SiteEvaluation } from "../compat/scoring.ts";
import {
  makeCorpus,
  makeCounts,
  makeSelection,
  parseReceiptV2,
  receiptPathFor,
  writeReceiptForFile,
} from "./receipt.ts";

const repoRoot = resolve(import.meta.dirname, "../..");
const fixturesDir = join(repoRoot, "tools/testing/fixtures/evidence/receipt-v2");

const INVALID_FIXTURES: Array<[string, string]> = [
  ["golden-invalid-dirty.json", "dirty"],
  ["golden-invalid-counts-sum.json", "counts"],
  ["golden-invalid-executed-sum.json", "executed"],
  ["golden-invalid-missing-binary-sha.json", "binarySha256"],
  ["golden-invalid-verdict-present.json", "verdict"],
  ["golden-invalid-bool-count.json", "integer"],
  ["golden-invalid-ci-order.json", "ciLow"],
  ["golden-invalid-engine-sha.json", "engineSha"],
  ["golden-invalid-raw-path.json", "rawSamples.path"],
  ["golden-invalid-inventory.json", "inventoryCount"],
];

test("accepts valid golden aux-engine/receipt/2 fixtures", () => {
  for (const name of ["golden-valid-conformance.json", "golden-valid-benchmark.json"]) {
    const text = readFileSync(join(fixturesDir, name), "utf8");
    const parsed = parseReceiptV2(parseJsonValue(text, name), name);
    assert.equal(parsed.dirty, false);
    assert.equal(parsed.schema, "aux-engine/receipt/2");
  }
});

test("rejects every invalid golden aux-engine/receipt/2 fixture", () => {
  for (const [name, expected] of INVALID_FIXTURES) {
    const text = readFileSync(join(fixturesDir, name), "utf8");
    assert.throws(
      () => parseReceiptV2(parseJsonValue(text, name), name),
      (error: Error) => error.message.includes(expected),
      `expected ${name} error to mention ${expected}`,
    );
  }
});

test("maps report paths to deterministic sidecar receipt paths", () => {
  assert.equal(receiptPathFor("/tmp/run/report.json"), "/tmp/run/report.receipt.json");
  assert.equal(receiptPathFor("/tmp/run/output.txt"), "/tmp/run/output.txt.receipt.json");
});

test("refuses to emit a receipt from a dirty git tree", () => {
  const repo = mkdtempSync(join(tmpdir(), "aux-receipt-dirty-"));
  execFileSync("git", ["init", "-q"], { cwd: repo });
  execFileSync("git", ["config", "user.name", "robzilla1738"], { cwd: repo });
  execFileSync(
    "git",
    ["config", "user.email", "135086771+robzilla1738@users.noreply.github.com"],
    { cwd: repo },
  );
  const tracked = join(repo, "engine.txt");
  writeFileSync(tracked, "clean\n", "utf8");
  execFileSync("git", ["add", "engine.txt"], { cwd: repo });
  execFileSync("git", ["commit", "-q", "-m", "init"], { cwd: repo });
  writeFileSync(tracked, "dirty\n", "utf8");

  const report = join(repo, "report.json");
  writeFileSync(report, "{}\n", "utf8");
  const binary = join(repo, "runner");
  writeFileSync(binary, "bin", "utf8");

  assert.throws(
    () =>
      writeReceiptForFile(report, {
        gate: "test/dirty-control",
        repoRoot: repo,
        binaryPath: binary,
        argv: ["runner"],
        startedAt: "2026-12-22T15:00:00Z",
        endedAt: "2026-12-22T15:00:01Z",
        corpus: makeCorpus("unit"),
        selection: makeSelection("full", null, 1),
        counts: makeCounts({ pass: 1 }),
        processModel: "in-process",
      }),
    /dirty/u,
  );
});

function makeSite(
  overallStatus: SiteEvaluation["overallStatus"],
  desktopCrashed: boolean,
  desktopTimedOut: boolean,
  narrowCrashed = false,
  narrowTimedOut = false,
): SiteEvaluation {
  const emptyViewport = (crashed: boolean, timedOut: boolean): SiteEvaluation["desktop"] => ({
    viewport: { name: "desktop", width: 1280, height: 800, dpr: 1 },
    chrome: {
      url: "https://example.com",
      finalUrl: "https://example.com",
      httpStatus: 200,
      title: "",
      wordCount: 0,
      textSnippet: "",
      domNodes: 0,
      bodyBytes: 0,
      jsExceptions: [],
      failedResources: [],
      screenshotPath: "",
      elapsedMs: 0,
      challengeDetected: false,
      authWallDetected: false,
      networkError: "",
      interactiveLinksCount: 0,
      interactiveControlsCount: 0,
      chromeScrollWorked: false,
      chromeFocusWorked: false,
    },
    aux: {
      ok: !crashed && !timedOut,
      exitCode: 0,
      signal: null,
      timedOut,
      crashed,
      screenshotPath: "",
      reportPath: "",
      elapsedMs: 0,
      stderr: "",
      failureCategory: "",
      failureSignature: "",
      telemetry: null,
    },
    comparison: null,
    heatmapPath: "",
    networkAvailable: true,
    botChallengeOrAuthWall: overallStatus === "challenge-blocked",
    auxPngProduced: false,
    meaningfulRender: false,
    meaningfulRejectReason: "",
    recognizablyCorrect: overallStatus === "recognizably-correct",
    visualFidelityScore: 0,
    interactiveUsability: "blocked",
    rootCauseBucket: "",
    rootCauseDetail: "",
  });
  return {
    site: {
      rank: 1,
      id: "s",
      url: "https://example.com",
      priority: false,
      category: "test",
      tags: [],
      interactiveProbe: "none",
    },
    desktop: emptyViewport(desktopCrashed, desktopTimedOut),
    narrow: emptyViewport(narrowCrashed, narrowTimedOut),
    overallStatus,
    primaryRootCauseBucket: "",
    primaryRootCauseDetail: "",
    combinedVisualFidelity: 0,
  };
}

test("countSiteResults buckets every site exclusively without false passes or double counts", () => {
  const counts = countSiteResults([
    makeSite("recognizably-correct", false, false),
    makeSite("meaningful-degraded", false, false),
    makeSite("non-meaningful-png", false, false),
    makeSite("failed", false, false),
    makeSite("challenge-blocked", false, false),
    makeSite("failed", true, false, false, true),
    makeSite("failed", false, true),
  ]);
  assert.deepEqual(counts, {
    total: 7,
    executed: 6,
    pass: 1,
    fail: 3,
    error: 0,
    timeout: 1,
    crash: 1,
    skip: 1,
    unrun: 0,
    manual: 0,
  });
});
