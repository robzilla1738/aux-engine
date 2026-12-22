import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import {
  deltaMinimize,
  generatePrograms,
  loadKnownDifferences,
  runOracle,
} from "./js-differential.ts";

test("generatePrograms produces >= 10,000 deterministic multi-statement programs across all families", () => {
  const first = generatePrograms(42, 10_000);
  const second = generatePrograms(42, 10_000);
  assert.equal(first.length, 10_000);
  assert.deepEqual(first[0], second[0]);
  assert.deepEqual(first[9_999], second[9_999]);
  const families = new Set(first.map((p) => p.family));
  assert.equal(families.size, 8);
  assert.ok(first.every((p) => p.statements.length >= 3));
});

test("deltaMinimize shrinks a multi-statement failing program to the single offending statement", () => {
  const stmts = [
    "print(1 + 2);",
    'print("abc".toUpperCase());',
    "print(Math.floor(3.7));",
    "print([1, 2, 3].join('-'));",
    "print(Object.keys({a: 1}).length);",
  ];
  const minimized = deltaMinimize(stmts, (subset) =>
    subset.some((s) => s.includes("Math.floor(3.7)")),
  );
  assert.deepEqual(minimized, ["print(Math.floor(3.7));"]);
});

test("loadKnownDifferences rejects wildcard and missing-citation entries", () => {
  const dir = mkdtempSync(join(tmpdir(), "aux-known-diff-test-"));
  try {
    const wildcardPath = join(dir, "wildcard.json");
    writeFileSync(
      wildcardPath,
      JSON.stringify([
        {
          id: "w1",
          caseId: "",
          sourceSubstring: "*",
          engines: ["chrome-v8"],
          specCitation: "ECMA-262 §1",
          reason: "too broad",
        },
      ]),
    );
    assert.throws(() => loadKnownDifferences(wildcardPath), /too broad/);

    const missingSpecPath = join(dir, "no-spec.json");
    writeFileSync(
      missingSpecPath,
      JSON.stringify([
        {
          id: "w2",
          caseId: "",
          sourceSubstring: "Math.floor(",
          engines: ["chrome-v8"],
          specCitation: "",
          reason: "no citation",
        },
      ]),
    );
    assert.throws(() => loadKnownDifferences(missingSpecPath), /specCitation/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("negative control catches seeded Math.floor(3.7) bug and minimizes reproducer", () => {
  const report = runOracle({
    seed: 20261222,
    count: 20,
    batchSize: 10,
    chromeBatchSize: 20,
    auxBin: "",
    chromeBin: "",
    useNodeV8: true,
    includeJsc: false,
    knownDifferencesPath: join(import.meta.dirname, "known-differences.json"),
    outputPath: "",
    negativeControl: true,
    maxMinimize: 5,
  });
  assert.ok(report.unexplainedDifferences.length >= 1);
  const hit = report.unexplainedDifferences.find((d) => d.caseId === "negctl-000000");
  assert.ok(hit, "expected negctl-000000 mismatch");
  assert.equal(hit.minimizedStatementCount, 1);
  assert.equal(hit.minimizedSource, "print(Math.floor(3.7));");
});
