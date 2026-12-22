// Golden-fixture and negative-control tests for the aux-engine/receipt/2 TS library.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

import { parseJsonValue } from "../compat/json-schema.ts";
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
