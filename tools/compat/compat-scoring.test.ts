// Verification tests for verbatim legacy v1 scoring, versioned v2 task-based scoring,
// and the pinned 100-site journey manifest.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import test from "node:test";

import { loadJourneyManifest, summarizeJourneyValidation } from "./journey-lab.ts";
import { asArray, asObject, asString, parseJsonValue } from "./json-schema.ts";
import {
  LEGACY_SCORING_VERSION,
  rescoreCompactEvidence,
  TASK_SCORING_VERSION,
} from "./task-scoring.ts";

const repoRoot = resolve(import.meta.dirname, "../..");
const evidenceDir = join(repoRoot, "evidence/compat-lab");

function readJsonObject(filePath: string) {
  return asObject(parseJsonValue(readFileSync(filePath, "utf8"), filePath), filePath);
}

test("legacy v1 scoring recomputation matches immutable historical reports verbatim", () => {
  const reports = [
    { file: "baseline-100-clean-2026-12-15.json", ready: 15, recD: 22, netAvail: 87 },
    { file: "wave3-100-2026-12-15.json", ready: 43, recD: 40, netAvail: 87 },
    { file: "wave4-100-2026-12-15.json", ready: 40, recD: 42, netAvail: 83 },
    { file: "wave5-100-2026-12-15.json", ready: 26, recD: 43, netAvail: 87 },
  ];

  for (const spec of reports) {
    const raw = readJsonObject(join(evidenceDir, spec.file));
    const dual = rescoreCompactEvidence(raw);

    assert.equal(dual.legacyScoringVersion, LEGACY_SCORING_VERSION);
    assert.equal(dual.taskScoringVersion, TASK_SCORING_VERSION);
    assert.equal(
      dual.legacyRecomputedMatchesStored,
      true,
      `${spec.file} legacy recomputation must match stored metrics verbatim`,
    );
    assert.equal(dual.legacyMetrics.totalSites, 100);
    assert.equal(dual.legacyMetrics.interactionReadyDesktop, spec.ready);
    assert.equal(dual.legacyMetrics.recognizablyCorrectDesktop, spec.recD);
    assert.equal(dual.legacyMetrics.chromeNetworkAvailable, spec.netAvail);

    // v2 task-based series keeps all 100 sites in allSites and reports matchedReachable separately.
    assert.equal(dual.taskBasedMetrics.allSites.denominator, 100);
    assert.equal(dual.taskBasedMetrics.matchedReachable.denominator, spec.netAvail);
    assert.equal(dual.taskBasedMetrics.priority.denominator, 20);
    assert.equal(
      dual.taskBasedMetrics.allSites.interactionStrictZeroErrorsDesktop,
      dual.legacyMetrics.interactionReadyDesktop,
    );
    assert.equal(
      dual.taskBasedMetrics.allSites.recognizableDesktop,
      dual.legacyMetrics.recognizablyCorrectDesktop,
    );
  }
});

test("v2 task-based scoring distinguishes functional probes from load-time module errors on Wave 4 vs Wave 5", () => {
  const w4 = rescoreCompactEvidence(readJsonObject(join(evidenceDir, "wave4-100-2026-12-15.json")));
  const w5 = rescoreCompactEvidence(readJsonObject(join(evidenceDir, "wave5-100-2026-12-15.json")));

  // Legacy strict zero-error readiness fell 40 -> 26 when Wave 5 enabled ES module execution.
  assert.equal(w4.legacyMetrics.interactionReadyDesktop, 40);
  assert.equal(w5.legacyMetrics.interactionReadyDesktop, 26);

  // Functional probe readiness (0 post-interaction errors) stays strictly >= strict zero-error readiness.
  assert.ok(
    w5.taskBasedMetrics.allSites.interactionFunctionalDesktop >
      w5.taskBasedMetrics.allSites.interactionStrictZeroErrorsDesktop,
    "Wave 5 functional probe readiness should exceed strict zero-error readiness due to load-time module errors",
  );
  assert.ok(w5.taskBasedMetrics.outcomes.interactiveWithLoadErrors > 0);
});

test("pinned 100-site journey manifest aligns 1:1 with corpus-100.json and includes all required fields", () => {
  const corpus = readJsonObject(join(evidenceDir, "corpus-100.json"));
  const corpusSites = asArray(corpus.sites, "corpus.sites").map((s, idx) =>
    asObject(s, `corpus.sites[${idx}]`),
  );
  const manifest = loadJourneyManifest(join(evidenceDir, "journeys-100.json"));

  assert.equal(manifest.totalSites, 100);
  assert.equal(manifest.journeys.length, corpusSites.length);
  assert.equal(manifest.corpusVersion, asString(corpus.version, "corpus.version"));

  for (let i = 0; i < corpusSites.length; i++) {
    const c = corpusSites[i];
    const j = manifest.journeys[i];
    assert.equal(j.id, asString(c.id, `corpus.sites[${i}].id`));
    assert.equal(j.initialUrl, asString(c.url, `corpus.sites[${i}].url`));
    assert.equal(j.rank, c.rank);
    assert.equal(j.priority, c.priority);
    assert.ok(j.allowedOrigins.length >= 1, `${j.id} must declare allowedOrigins`);
    assert.equal(j.precondition.rejectChallengeOrAuthWall, true);
    assert.equal(j.postcondition.mustStayInAllowedOrigins, true);
    assert.equal(j.reset.strategy, "dispose-browser-context");
    assert.equal(j.reset.disposableProfile, true);
    assert.ok(j.timeoutMs >= 10_000);
    assert.ok(j.evidence.requiredFields.includes("engineSha"));
    assert.ok(j.evidence.requiredFields.includes("chromeVersion"));
  }
});

test("journey validation summary preserves all-site denominator and computes matched-reachable separately", () => {
  const summary = summarizeJourneyValidation([
    {
      rank: 1,
      id: "site-a",
      priority: true,
      category: "priority",
      inputKind: "text-input",
      postconditionKind: "input-value-updated",
      execution: {
        status: "passed",
        reason: "ok",
        initialUrl: "https://a.example",
        loadedUrl: "https://a.example/",
        finalUrl: "https://a.example/",
        httpStatus: 200,
        originAllowed: true,
        challengeOrAuthWall: false,
        challengeKind: "",
        preconditionMet: true,
        preconditionDetail: "ok",
        inputApplied: true,
        inputDetail: "ok",
        postconditionMet: true,
        postconditionDetail: "ok",
        jsExceptionsBefore: 0,
        jsExceptionsAfter: 0,
        resetCompleted: true,
        elapsedMs: 1000,
      },
    },
    {
      rank: 2,
      id: "site-b",
      priority: true,
      category: "priority",
      inputKind: "navigate-same-origin-link",
      postconditionKind: "same-origin-navigation",
      execution: {
        status: "blocked-external",
        reason: "external-gate (http-403)",
        initialUrl: "https://b.example",
        loadedUrl: "https://b.example/",
        finalUrl: "https://b.example/",
        httpStatus: 403,
        originAllowed: true,
        challengeOrAuthWall: true,
        challengeKind: "http-403",
        preconditionMet: false,
        preconditionDetail: "",
        inputApplied: false,
        inputDetail: "",
        postconditionMet: false,
        postconditionDetail: "",
        jsExceptionsBefore: 0,
        jsExceptionsAfter: 0,
        resetCompleted: true,
        elapsedMs: 500,
      },
    },
  ]);

  assert.equal(summary.allSitesDenominator, 2);
  assert.equal(summary.allSitesPassed, 1);
  assert.equal(summary.allSitesBlockedExternal, 1);
  assert.equal(summary.matchedReachableDenominator, 1);
  assert.equal(summary.matchedReachablePassed, 1);
  assert.equal(summary.matchedReachablePassRatePct, 100);
});

test("saved Chrome for Testing 100-site journey validation evidence is complete and integrates with v2 scoring", () => {
  const validation = readJsonObject(
    join(evidenceDir, "journeys-100-chrome-validation-2026-12-15.json"),
  );
  assert.equal(asString(validation.schema, "schema"), "aux-engine/compat-journeys-validation@1");
  assert.ok(asString(validation.engineSha, "engineSha").length >= 7);
  assert.ok(asString(validation.chromeVersion, "chromeVersion").length > 0);

  const summary = asObject(validation.summary, "summary");
  assert.equal(summary.allSitesDenominator, 100);
  const results = asArray(validation.results, "results").map((r, idx) =>
    asObject(r, `results[${idx}]`),
  );
  assert.equal(results.length, 100);

  const statusMap = new Map<string, "passed" | "failed" | "blocked-external">();
  for (const row of results) {
    const id = asString(row.id, "row.id");
    const exec = asObject(row.execution, "row.execution");
    const st = asString(exec.status, "exec.status");
    if (st === "passed" || st === "failed" || st === "blocked-external") {
      statusMap.set(id, st);
    } else {
      assert.fail(`Unexpected journey status '${st}' for ${id}`);
    }
  }

  const w5 = rescoreCompactEvidence(
    readJsonObject(join(evidenceDir, "wave5-100-2026-12-15.json")),
    statusMap,
  );
  assert.equal(w5.legacyRecomputedMatchesStored, true);
  assert.equal(w5.taskBasedMetrics.allSites.journeyValidated, 100);
  assert.equal(w5.taskBasedMetrics.allSites.journeyPassed, summary.allSitesPassed);
  assert.equal(w5.taskBasedMetrics.allSites.journeyFailed, summary.allSitesFailed);
  assert.equal(
    w5.taskBasedMetrics.allSites.journeyBlockedExternal,
    summary.allSitesBlockedExternal,
  );
});
