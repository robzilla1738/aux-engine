// Verification tests for verbatim legacy v1 scoring, versioned v2 task-based scoring,
// and the pinned 100-site journey manifest.

import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { deflateSync } from "node:zlib";

import {
  detectChallengeUrl,
  isCdpTransportError,
  runWithSingleFlightRecovery,
} from "./cdp-oracle.ts";
import {
  computeTimingSummary,
  computeWaveRegressions,
  generateDashboardHtml,
  loadHistoryTrends,
  summarizeFailureCategories,
} from "./dashboard.ts";
import { loadJourneyManifest, summarizeJourneyValidation } from "./journey-lab.ts";
import { asArray, asObject, asString, parseJsonValue } from "./json-schema.ts";
import {
  classifyNativeJourneyOutcome,
  classifyNativeJourneyStrict,
  comparePngCaptures,
  inspectPngCapture,
  mergeResumedJourneys,
  parseBatchSpec,
  parseNativeReceipt,
  resolveAeShellBinary,
  selectJourneysForRun,
  translatePinnedJourneyToNativeScript,
  writeJourneyArtifacts,
} from "./native-journey-lab.ts";
import {
  auditHistoricalNativeReport,
  computeNativeHeadlessOverlap,
  loadNativeJourneyReport,
  NATIVE_JOURNEY_REPORT_SCHEMA,
  NATIVE_JOURNEY_REPORT_SCHEMA_V3,
  NATIVE_SCORING_LEGACY,
  NATIVE_SCORING_STRICT,
  parseNativeJourneyReport,
  summarizeNativeJourneyDual,
  summarizeNativeJourneyReport,
} from "./native-report.ts";
import { summarizeCorpus } from "./scoring.ts";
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

test("detectChallengeUrl flags js_challenge and Cloudflare challenge URLs without false positives", () => {
  assert.equal(
    detectChallengeUrl("https://www.reddit.com/?solution=abc&js_challenge=1&jsc_token=xyz"),
    "url-js-challenge",
  );
  assert.equal(
    detectChallengeUrl("https://example.com/cdn-cgi/challenge-platform/h/b/orchestrate"),
    "url-cloudflare-challenge",
  );
  assert.equal(detectChallengeUrl("https://withaux.com/features"), "");
  assert.equal(detectChallengeUrl("https://github.com/rust-lang/rust"), "");
});

test("native journey report schema validates strictly and reports matched-reachable separately", () => {
  const sample = parseNativeJourneyReport({
    schema: NATIVE_JOURNEY_REPORT_SCHEMA,
    runLabel: "wave6-native-smoke-5",
    generatedAt: "2026-12-15T12:50:00.000Z",
    engineSha: "ee95990b3bd5c16396e11eca7fcc29ee3316fa96",
    shellTarget: "Aux Engine Preview.app",
    chromeVersion: "160.0.8195.7",
    viewport: { width: 1120, height: 760, dpr: 2 },
    journeys: [
      {
        id: "withaux-com",
        url: "https://withaux.com",
        priority: true,
        status: "passed",
        renderOk: true,
        scriptsExecuted: 13,
        scriptErrors: 0,
        navigationOk: true,
        inputOk: true,
        crashed: false,
        timedOut: false,
        elapsedMs: 1200,
        detail: "ok",
      },
      {
        id: "openai-com",
        url: "https://openai.com",
        priority: true,
        status: "blocked-external",
        renderOk: false,
        scriptsExecuted: 0,
        scriptErrors: 0,
        navigationOk: false,
        inputOk: false,
        crashed: false,
        timedOut: false,
        elapsedMs: 400,
        detail: "cloudflare-challenge",
      },
    ],
  });

  const sum = summarizeNativeJourneyReport(sample);
  assert.equal(sum.allDenominator, 2);
  assert.equal(sum.allPassed, 1);
  assert.equal(sum.allBlockedExternal, 1);
  assert.equal(sum.matchedReachableDenominator, 1);
  assert.equal(sum.matchedReachablePassed, 1);
  assert.equal(sum.matchedReachablePassRatePct, 100);

  assert.throws(() => parseNativeJourneyReport({ schema: "wrong-schema" }));
});

test("dashboard renders dual-series v2 table, Wave 3->4->5 transitions, and separate native section", () => {
  const outDir = mkdtempSync(join(tmpdir(), "aux-compat-dash-"));
  try {
    const sampleNative = parseNativeJourneyReport({
      schema: NATIVE_JOURNEY_REPORT_SCHEMA,
      runLabel: "wave6-native-smoke-5",
      generatedAt: "2026-12-15T12:50:00.000Z",
      engineSha: "ee95990b3bd5c16396e11eca7fcc29ee3316fa96",
      shellTarget: "Aux Engine Preview.app",
      viewport: { width: 1120, height: 760, dpr: 2 },
      journeys: [
        {
          id: "withaux-com",
          url: "https://withaux.com",
          priority: true,
          status: "passed",
          renderOk: true,
          scriptsExecuted: 13,
          scriptErrors: 0,
          navigationOk: true,
          inputOk: true,
          crashed: false,
          timedOut: false,
          elapsedMs: 1200,
          detail: "native smoke ok",
        },
      ],
    });
    const w5Dual = rescoreCompactEvidence(
      readJsonObject(join(evidenceDir, "wave5-100-2026-12-15.json")),
    );
    const htmlPath = generateDashboardHtml(
      outDir,
      evidenceDir,
      "wave5-dashboard-check",
      "2026-12-15T12:50:00.000Z",
      "160.0.8195.7",
      summarizeCorpus([]),
      [],
      [],
      null,
      [sampleNative],
      w5Dual.taskBasedMetrics,
    );
    const html = readFileSync(htmlPath, "utf8");
    assert.ok(html.includes("v1-legacy + v2-task-based"));
    assert.ok(html.includes("Matched Reachable (Separate Denominator)"));
    assert.ok(html.includes("Wave-to-Wave Transition Matrix"));
    assert.ok(html.includes("wave4-100-2026-12-15</b> → <b>wave5-100-2026-12-15"));
    assert.ok(html.includes("Native Window Verification (ae-shell — Reported Separately from Headless)"));
    assert.ok(html.includes("wave6-native-smoke-5"));
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
});

test("native-journey-lab translates all 3 pinned journey kinds to shell-ui Batch 2 directives", () => {
  const manifest = loadJourneyManifest(join(evidenceDir, "journeys-100.json"));

  const withaux = manifest.journeys.find((j) => j.id === "withaux-com");
  assert.ok(withaux);
  const navScript = translatePinnedJourneyToNativeScript(withaux, "/tmp/before.png", "/tmp/after.png");
  assert.equal(navScript.expectsNavigation, true);
  assert.ok(navScript.scriptText.includes("click_omnibox\ntype https://withaux.com\nkey Enter\n"));
  assert.ok(navScript.scriptText.includes("assert_origin_allowed https://withaux.com, https://www.withaux.com\n"));
  assert.ok(navScript.scriptText.includes("assert_visible_words_gte 10\n"));
  assert.ok(navScript.scriptText.includes("save_url\n"));
  assert.ok(navScript.scriptText.includes("click_same_origin_link https://withaux.com, https://www.withaux.com\n"));
  assert.ok(navScript.scriptText.includes("assert_url_changed\n"));
  assert.ok(navScript.scriptText.includes("click_back\n"));
  assert.ok(navScript.scriptText.endsWith("close\n"));

  const google = manifest.journeys.find((j) => j.id === "google-com");
  assert.ok(google);
  const textScript = translatePinnedJourneyToNativeScript(google, "/tmp/b.png", "/tmp/a.png");
  assert.equal(textScript.expectsNavigation, false);
  assert.ok(textScript.scriptText.includes("focus_text_input\ntype aux engine\n"));
  assert.ok(textScript.scriptText.includes("assert_focused_value_contains aux engine\n"));

  const archive = manifest.journeys.find((j) => j.id === "archive-org");
  assert.ok(archive);
  const scrollScript = translatePinnedJourneyToNativeScript(archive, "/tmp/b.png", "/tmp/a.png");
  assert.ok(scrollScript.scriptText.includes("scroll_down 360\n"));
  assert.ok(scrollScript.scriptText.includes("key Tab\n"));
  assert.ok(scrollScript.scriptText.includes("assert_scroll_or_focus_changed 80\n"));
});

test("native-journey-lab parses Batch 2 ae-shell receipts and classifies pass, missing screenshot, and challenge URLs", () => {
  const receipt = parseNativeReceipt(
    [
      "events_handled=42",
      "clicks=4",
      "keys=28",
      "navigations=3",
      "navigations_stopped=0",
      "navigation_failure=",
      "scripts_executed=13",
      "script_errors=0",
      "backing_scale=2",
      "journey_steps=16",
      "journey_log=assert_no_error_page:ok | assert_url_changed:ok",
      "final_url=https://withaux.com/features",
      "visible_words=984",
      "scroll_y=120",
      "crashed=false",
      "error_page=false",
    ].join("\n"),
  );
  assert.equal(receipt.scriptsExecuted, 13);
  assert.equal(receipt.scriptErrors, 0);
  assert.equal(receipt.backingScale, 2);
  assert.equal(receipt.journeySteps, 16);
  assert.equal(receipt.finalUrl, "https://withaux.com/features");
  assert.equal(receipt.visibleWords, 984);
  assert.equal(receipt.scrollY, 120);
  assert.equal(receipt.crashed, false);
  assert.equal(receipt.errorPage, false);

  const ok = classifyNativeJourneyOutcome(0, null, false, receipt, "", true, true);
  assert.equal(ok.status, "passed");
  assert.equal(ok.renderOk, true);
  assert.equal(ok.navigationOk, true);
  assert.equal(ok.inputOk, true);

  const missingShot = classifyNativeJourneyOutcome(0, null, false, receipt, "", false, true);
  assert.equal(missingShot.status, "failed");
  assert.equal(missingShot.detail, "missing-or-empty-native-screenshot");

  const challengeRedirect = classifyNativeJourneyOutcome(
    0,
    null,
    false,
    { ...receipt, finalUrl: "https://www.reddit.com/?js_challenge=1&jsc_token=abc" },
    "",
    true,
    false,
  );
  assert.equal(challengeRedirect.status, "blocked-external");
  assert.equal(challengeRedirect.detail, "url-js-challenge");

  const blocked = classifyNativeJourneyOutcome(
    1,
    null,
    false,
    { ...receipt, navigationFailure: "HTTP 403 cloudflare challenge", journeyLog: "" },
    "",
    false,
    true,
  );
  assert.equal(blocked.status, "blocked-external");
});

test("Wave 6 evidence reports at b43213b4a pass dual-series and native schema integrity checks", () => {
  const w6Raw = readJsonObject(join(evidenceDir, "wave6-100-2026-12-15.json"));
  assert.equal(asString(w6Raw.engineSha, "w6.engineSha"), "b43213b4a6c119d27257b05d347f52335c6a32e6");
  const w6Dual = rescoreCompactEvidence(w6Raw);
  assert.equal(w6Dual.legacyRecomputedMatchesStored, true);
  assert.equal(w6Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(w6Dual.taskBasedMetrics.matchedReachable.denominator, 87);

  const smoke = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-smoke-wave6-2026-12-15.json"),
  );
  assert.equal(smoke.engineSha, "b43213b4a6c119d27257b05d347f52335c6a32e6");
  const smokeSum = summarizeNativeJourneyReport(smoke);
  assert.equal(smokeSum.allDenominator, 6);
  assert.equal(smokeSum.allPassed, 5);

  const pinned12 = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-pinned12-wave6-2026-12-15.json"),
  );
  assert.equal(pinned12.engineSha, "b43213b4a6c119d27257b05d347f52335c6a32e6");
  const pinned12Sum = summarizeNativeJourneyReport(pinned12);
  assert.equal(pinned12Sum.allDenominator, 12);
  assert.equal(pinned12Sum.allPassed, 7);

  const overlap = computeNativeHeadlessOverlap(pinned12, w6Raw);
  assert.equal(overlap.nativeDenominator, 12);
  assert.equal(overlap.nativePassed, 7);
  assert.equal(overlap.headlessDenominator, 100);
  assert.equal(overlap.headlessRecognizableDesktop, 47);
  assert.equal(overlap.matchedSiteCount, 12);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 6);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 4);
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("react-dev"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("rust-lang-org"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("docs-rs"));
});

test("native-journey-lab batch slicing and resume merging preserve full 100-site corpus order", () => {
  const manifest = loadJourneyManifest(join(evidenceDir, "journeys-100.json"));
  assert.deepEqual(parseBatchSpec("0:25"), { offset: 0, limit: 25 });
  assert.deepEqual(parseBatchSpec("25:25"), { offset: 25, limit: 25 });
  assert.throws(() => parseBatchSpec("-1:10"));
  assert.throws(() => parseBatchSpec("0:0"));
  assert.throws(() => parseBatchSpec("abc"));

  const all100 = selectJourneysForRun(manifest.journeys, false, null, null);
  assert.equal(all100.length, 100);
  const batch2 = selectJourneysForRun(manifest.journeys, false, null, parseBatchSpec("25:25"));
  assert.equal(batch2.length, 25);
  assert.equal(batch2[0].rank, 26);
  assert.equal(batch2[24].rank, 50);

  const pinned12 = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-pinned12-wave6-2026-12-15.json"),
  );
  const completedMap = new Map(pinned12.journeys.map((j) => [j.id, j]));
  const merged = mergeResumedJourneys(manifest.journeys, completedMap);
  assert.equal(merged.length, 12);
  assert.equal(merged[0].id, "withaux-com");
  assert.equal(merged[merged.length - 1].id, "docs-rs");
});

test("Wave 7 evidence reports at 896f836bf pass dual-series and native schema integrity checks", () => {
  const wave7Sha = "896f836bf6f85a54997a3a399442fe531b8170ec";
  const w7Raw = readJsonObject(join(evidenceDir, "wave7-100-2026-12-15.json"));
  assert.equal(asString(w7Raw.engineSha, "w7.engineSha"), wave7Sha);
  const w7Dual = rescoreCompactEvidence(w7Raw);
  assert.equal(w7Dual.legacyRecomputedMatchesStored, true);
  assert.equal(w7Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(w7Dual.taskBasedMetrics.matchedReachable.denominator, 87);
  assert.equal(w7Dual.taskBasedMetrics.allSites.recognizableDesktop, 52);
  assert.equal(w7Dual.taskBasedMetrics.allSites.strongFidelityDesktop, 26);

  const smoke = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-smoke-wave7-2026-12-15.json"),
  );
  assert.equal(smoke.engineSha, wave7Sha);
  const smokeSum = summarizeNativeJourneyReport(smoke);
  assert.equal(smokeSum.allDenominator, 6);
  assert.equal(smokeSum.allPassed, 4);

  const native35 = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-wave7-2026-12-15.json"),
  );
  assert.equal(native35.engineSha, wave7Sha);
  const native35Sum = summarizeNativeJourneyReport(native35);
  assert.equal(native35Sum.allDenominator, 35);
  assert.equal(native35Sum.allPassed, 23);

  const overlap = computeNativeHeadlessOverlap(native35, w7Raw);
  assert.equal(overlap.nativeDenominator, 35);
  assert.equal(overlap.nativePassed, 23);
  assert.equal(overlap.headlessDenominator, 100);
  assert.equal(overlap.headlessRecognizableDesktop, 52);
  assert.equal(overlap.matchedSiteCount, 35);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 23);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 8);
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("withaux-com"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("tailwindcss-com"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("threejs-org"));
});

test("Wave 8 evidence reports at b4944573e pass dual-series, native-100 overlap, and quiet-host perf integrity checks", () => {
  const wave8Sha = "b4944573eb5edf862f742507198c861806cae5ba";
  const w8Raw = readJsonObject(join(evidenceDir, "wave8-100-2026-12-15.json"));
  assert.equal(asString(w8Raw.engineSha, "w8.engineSha"), wave8Sha);
  assert.equal(asString(w8Raw.chromeVersion, "w8.chromeVersion"), "160.0.8195.7");
  const w8Dual = rescoreCompactEvidence(w8Raw);
  assert.equal(w8Dual.legacyRecomputedMatchesStored, true);
  assert.equal(w8Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(w8Dual.taskBasedMetrics.matchedReachable.denominator, 87);
  assert.equal(w8Dual.taskBasedMetrics.allSites.meaningfulDesktop, 70);
  assert.equal(w8Dual.taskBasedMetrics.allSites.recognizableDesktop, 62);
  assert.equal(w8Dual.taskBasedMetrics.allSites.strongFidelityDesktop, 40);
  assert.equal(w8Dual.taskBasedMetrics.allSites.interactionStrictZeroErrorsDesktop, 51);
  assert.equal(w8Dual.taskBasedMetrics.priority.strongFidelityDesktop, 6);

  const smoke = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-smoke-wave8-2026-12-15.json"),
  );
  assert.equal(smoke.engineSha, wave8Sha);
  assert.equal(smoke.chromeVersion, "160.0.8195.7");
  const smokeSum = summarizeNativeJourneyReport(smoke);
  assert.equal(smokeSum.allDenominator, 6);
  assert.equal(smokeSum.allPassed, 5);
  assert.equal(smokeSum.crashes, 0);

  const native100 = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-100-wave8-2026-12-15.json"),
  );
  assert.equal(native100.engineSha, wave8Sha);
  assert.equal(native100.chromeVersion, "160.0.8195.7");
  const native100Sum = summarizeNativeJourneyReport(native100);
  assert.equal(native100Sum.allDenominator, 100);
  assert.equal(native100Sum.allPassed, 42);
  assert.equal(native100Sum.matchedReachableDenominator, 93);
  assert.equal(native100Sum.crashes, 0);

  const overlap = computeNativeHeadlessOverlap(native100, w8Raw);
  assert.equal(overlap.nativeDenominator, 100);
  assert.equal(overlap.nativePassed, 42);
  assert.equal(overlap.headlessDenominator, 100);
  assert.equal(overlap.headlessRecognizableDesktop, 62);
  assert.equal(overlap.matchedSiteCount, 100);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 34);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 5);
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("withaux-com"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("rust-lang-org"));
  assert.ok(overlap.nativePassedOnRecognizableIds.includes("supabase-com"));

  for (const file of [
    "perf-rss-wave8-2026-12-15.json",
    "interaction-fixtures-wave8-2026-12-15.json",
    "native-perf-wave8-2026-12-15.json",
    "native-retina-perf-wave8-2026-12-15.json",
  ]) {
    const obj = readJsonObject(join(evidenceDir, file));
    assert.equal(asString(obj.engineSha, `${file}.engineSha`), wave8Sha);
    assert.equal(asString(obj.chromeVersion, `${file}.chromeVersion`), "160.0.8195.7");
  }
});

test("Wave 10 release dashboard renders multi-wave progression, regressions, before/after pairs, native parity, failure breakdown, timings, exact SHAs, and copyable repros", () => {
  const trends = loadHistoryTrends(evidenceDir);
  const labels = trends.map((t) => t.label);
  const idxClean = labels.indexOf("baseline-100-clean-2026-12-15");
  const idxW3 = labels.indexOf("wave3-100-2026-12-15");
  const idxW4 = labels.indexOf("wave4-100-2026-12-15");
  const idxW5 = labels.indexOf("wave5-100-2026-12-15");
  const idxW6 = labels.indexOf("wave6-100-2026-12-15");
  const idxW7 = labels.indexOf("wave7-100-2026-12-15");
  const idxW8 = labels.indexOf("wave8-100-2026-12-15");
  assert.ok(
    idxClean >= 0 &&
      idxClean < idxW3 &&
      idxW3 < idxW4 &&
      idxW4 < idxW5 &&
      idxW5 < idxW6 &&
      idxW6 < idxW7 &&
      idxW7 < idxW8,
  );

  const w6Trend = trends[idxW6];
  const w7Trend = trends[idxW7];
  const w8Trend = trends[idxW8];
  const regressions = computeWaveRegressions(w6Trend, w7Trend);
  assert.ok(regressions.length > 0);
  const regById = new Map(regressions.map((r) => [r.id, r]));
  assert.ok(regById.get("linear-app")?.kinds.includes("lost-recognizable"));
  assert.ok(regById.get("withaux-com")?.kinds.includes("fidelity-drop"));

  const w8Sites = [...w8Trend.sitesById.values()];
  const failureBreakdown = summarizeFailureCategories(w8Sites);
  const totalCategorized = failureBreakdown.reduce((sum, row) => sum + row.count, 0);
  assert.equal(totalCategorized, 100);
  assert.equal(failureBreakdown.find((r) => r.category === "recognizably-correct")?.count, 62);
  assert.equal(failureBreakdown.find((r) => r.category === "process-crash")?.count, 0);

  const timing = computeTimingSummary([100, 300, 200, 400, 500]);
  assert.deepEqual(timing, { count: 5, minMs: 100, p50Ms: 300, p90Ms: 400, maxMs: 500, meanMs: 300 });

  const outDir = mkdtempSync(join(tmpdir(), "aux-compat-rc-dash-"));
  try {
    const w8Dual = rescoreCompactEvidence(
      readJsonObject(join(evidenceDir, "wave8-100-2026-12-15.json")),
    );
    const native100 = loadNativeJourneyReport(
      join(evidenceDir, "native-journeys-100-wave8-2026-12-15.json"),
    );
    const htmlPath = generateDashboardHtml(
      outDir,
      evidenceDir,
      "wave8-rc-dashboard-check",
      "2026-12-15T23:30:00.000Z",
      "160.0.8195.7",
      w8Dual.legacyMetrics,
      [],
      [],
      null,
      [native100],
      w8Dual.taskBasedMetrics,
      {
        engineSha: "b4944573eb5edf862f742507198c861806cae5ba",
        reportPath: "evidence/compat-lab/wave8-100-2026-12-15.json",
        screenshotPairs: [
          {
            id: "withaux-com",
            label: "withaux.com Desktop (W7 vs W8)",
            beforeLabel: "Wave 7 (896f836bf)",
            beforePath: "",
            afterLabel: "Wave 8 (b4944573e)",
            afterPath: "",
            caption: "Fidelity 71.6 -> 93.5 + warm latency 5.97s -> 3.78s",
          },
        ],
      },
    );
    const html = readFileSync(htmlPath, "utf8");
    assert.ok(html.includes("Full Multi-Wave Progression (baseline-100-clean → Latest)"));
    assert.ok(html.includes("baseline-100-clean-2026-12-15"));
    assert.ok(html.includes("wave8-100-2026-12-15"));
    assert.ok(html.includes("Regressions &amp; Losses (wave7-100-2026-12-15 → wave8-100-2026-12-15)"));
    assert.ok(html.includes("Explicit Before / After Visual Comparison Pairs"));
    assert.ok(html.includes("withaux.com Desktop (W7 vs W8)"));
    assert.ok(html.includes("Site-Level Native vs Headless Task Table"));
    assert.ok(html.includes("Verified on Recognizable"));
    assert.ok(html.includes("Failure Category Breakdown (All 100 Sites)"));
    assert.ok(html.includes("Timings &amp; Perf / RSS Summary"));
    assert.ok(html.includes("live-withaux-com"));
    assert.ok(html.includes("Engine &amp; Report Provenance (Exact SHAs)"));
    assert.ok(html.includes("b4944573eb5edf862f742507198c861806cae5ba"));
    assert.ok(html.includes("Copyable Reproduction Commands"));
    assert.ok(html.includes("onclick=\"copyCmd(this)\""));
  } finally {
    rmSync(outDir, { recursive: true, force: true });
  }
});

// Minimal RGBA PNG writer for deterministic negative/positive capture tests.
function crc32(buf: Buffer): number {
  let c = 0xffffffff;
  for (const byte of buf) {
    c ^= byte;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const tag = Buffer.from(type, "ascii");
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([tag, data])), 0);
  return Buffer.concat([len, tag, data, crc]);
}

function writeTestPng(
  filePath: string,
  width: number,
  height: number,
  pattern: "blank" | "variant-a" | "variant-b" | "chrome-only-diff",
): void {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // 8-bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const stride = width * 4;
  const raw = Buffer.alloc(height * (1 + stride));
  const chromeRows = Math.floor(height * 0.25);
  for (let y = 0; y < height; y++) {
    const rowOff = y * (1 + stride);
    raw[rowOff] = 0; // Filter: None
    for (let x = 0; x < width; x++) {
      const p = rowOff + 1 + x * 4;
      if (pattern === "blank") {
        raw[p] = 255;
        raw[p + 1] = 255;
        raw[p + 2] = 255;
        raw[p + 3] = 255;
      } else if (pattern === "variant-a") {
        raw[p] = (x * 3) & 0xff;
        raw[p + 1] = (y * 2) & 0xff;
        raw[p + 2] = ((x + y) >> 1) & 0xff;
        raw[p + 3] = 255;
      } else if (pattern === "chrome-only-diff") {
        if (y < chromeRows) {
          // Mutate ONLY top chrome strip while keeping web viewport identical to variant-a.
          raw[p] = ((width - x) * 5 + 90) & 0xff;
          raw[p + 1] = ((height - y) * 3 + 120) & 0xff;
          raw[p + 2] = (x ^ 0xa5) & 0xff;
          raw[p + 3] = 255;
        } else {
          raw[p] = (x * 3) & 0xff;
          raw[p + 1] = (y * 2) & 0xff;
          raw[p + 2] = ((x + y) >> 1) & 0xff;
          raw[p + 3] = 255;
        }
      } else {
        raw[p] = ((width - x) * 2 + 40) & 0xff;
        raw[p + 1] = ((height - y) * 3 + 20) & 0xff;
        raw[p + 2] = (x ^ y) & 0xff;
        raw[p + 3] = 255;
      }
    }
  }

  const sig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const png = Buffer.concat([
    sig,
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
  writeFileSync(filePath, png);
}

function makePassingNavJourneyLog(beforePath: string, afterPath: string): string[] {
  return [
    "click_omnibox",
    "type:https://withaux.com",
    "key:Return",
    "wait_idle:ok",
    "assert_no_error_page:ok",
    "assert_origin_allowed:https://withaux.com",
    "assert_visible_words:1200>=10",
    "save_url:https://withaux.com/",
    `screenshot:${beforePath}`,
    "click_same_origin_link:Features->https://withaux.com/features",
    "wait_idle:ok",
    "assert_no_error_page:ok",
    "assert_url_changed:https://withaux.com/features",
    "assert_origin_allowed:https://withaux.com",
    "assert_visible_words:840>=10",
    `screenshot:${afterPath}`,
    "click_back",
    "wait_ms:300",
    "assert_no_error_page:ok",
    "assert_origin_allowed:https://withaux.com",
    "close",
  ];
}

function makePassingTextInputLog(beforePath: string, afterPath: string): string[] {
  return [
    "click_omnibox",
    "type:https://wikipedia.org",
    "key:Return",
    "wait_idle:ok",
    "assert_no_error_page:ok",
    "assert_origin_allowed:https://www.wikipedia.org",
    "assert_visible_words:900>=10",
    "save_url:https://www.wikipedia.org/",
    `screenshot:${beforePath}`,
    "focus_text_input:searchInput",
    "type:aux engine",
    "wait_ms:250",
    "assert_no_error_page:ok",
    "assert_focused_value:aux engine",
    "assert_origin_allowed:https://www.wikipedia.org",
    `screenshot:${afterPath}`,
    "close",
  ];
}

test("v3-strict PNG decoder validates real distinct captures and rejects blank, undersized, corrupt, and stale PNGs", () => {
  const dir = mkdtempSync(join(tmpdir(), "aux-strict-png-"));
  try {
    const beforePath = join(dir, "before.png");
    const afterPath = join(dir, "after.png");
    const blankPath = join(dir, "blank.png");
    const smallPath = join(dir, "small.png");
    const fakePath = join(dir, "fake.png");
    const stalePath = join(dir, "stale.png");

    const runStarted = Date.now() - 10;
    writeTestPng(beforePath, 360, 260, "variant-a");
    writeTestPng(afterPath, 360, 260, "variant-b");
    writeTestPng(blankPath, 360, 260, "blank");
    writeTestPng(smallPath, 64, 64, "variant-a");
    writeFileSync(fakePath, Buffer.alloc(4096, 0x41));
    writeTestPng(stalePath, 360, 260, "variant-a");
    const oldTime = new Date(Date.now() - 60_000);
    utimesSync(stalePath, oldTime, oldTime);

    const before = inspectPngCapture(beforePath, 320, 240, runStarted);
    const after = inspectPngCapture(afterPath, 320, 240, runStarted);
    assert.equal(before.valid, true);
    assert.equal(after.valid, true);
    assert.equal(before.stale, false);
    assert.equal(after.stale, false);

    const diff = comparePngCaptures(before, after, 200);
    assert.equal(diff.distinct, true);
    assert.ok(diff.pixelDiffRatio > 0.5);

    const blank = inspectPngCapture(blankPath, 320, 240, runStarted);
    assert.equal(blank.valid, false);
    assert.ok(blank.reason.startsWith("blank-or-monochrome-capture"));

    const small = inspectPngCapture(smallPath, 320, 240, runStarted);
    assert.equal(small.valid, false);
    assert.ok(small.reason.startsWith("dimensions-too-small"));

    const fake = inspectPngCapture(fakePath, 320, 240, runStarted);
    assert.equal(fake.valid, false);
    assert.equal(fake.reason, "invalid-png-signature");

    const stale = inspectPngCapture(stalePath, 320, 240, runStarted);
    assert.equal(stale.valid, false);
    assert.equal(stale.stale, true);
    assert.equal(stale.reason, "stale-capture-mtime");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("v3-strict negative suite catches all 6 loopholes: skipped clicks, stale images, frozen page, early exit, wrong destination, and lost focus", () => {
  const manifest = loadJourneyManifest(join(evidenceDir, "journeys-100.json"));
  const withaux = manifest.journeys.find((j) => j.id === "withaux-com");
  const wiki = manifest.journeys.find((j) => j.id === "wikipedia-org");
  assert.ok(withaux);
  assert.ok(wiki);

  const dir = mkdtempSync(join(tmpdir(), "aux-strict-neg-"));
  try {
    const beforePath = join(dir, "before.png");
    const afterPath = join(dir, "after.png");
    const staleAfterPath = join(dir, "stale-after.png");

    const runStarted = Date.now() - 10;
    writeTestPng(beforePath, 360, 260, "variant-a");
    writeTestPng(afterPath, 360, 260, "variant-b");
    writeTestPng(staleAfterPath, 360, 260, "variant-b");
    const staleDate = new Date(Date.now() - 120_000);
    utimesSync(staleAfterPath, staleDate, staleDate);

    const beforeCap = inspectPngCapture(beforePath, 320, 240, runStarted);
    const afterCap = inspectPngCapture(afterPath, 320, 240, runStarted);
    const staleAfterCap = inspectPngCapture(staleAfterPath, 320, 240, runStarted);

    const navTranslated = translatePinnedJourneyToNativeScript(withaux, beforePath, afterPath);
    const validNavSteps = makePassingNavJourneyLog(beforePath, afterPath);
    const baseNavReceipt = parseNativeReceipt(
      [
        "events_handled=12",
        "clicks=0",
        "keys=0",
        "navigations=2",
        "navigations_stopped=0",
        "navigation_failure=",
        "scripts_executed=25",
        "script_errors=0",
        "backing_scale=2",
        "frames_presented=14",
        "close_reason=user-closed",
        "typed_refused=0",
        `journey_steps=${validNavSteps.length}`,
        `journey_log=${validNavSteps.join(" | ")}`,
        "final_url=https://withaux.com/",
        "visible_words=1200",
        "scroll_y=0",
        "crashed=false",
        "error_page=false",
      ].join("\n"),
    );

    // Control: genuinely complete navigation journey passes both legacy and v3-strict.
    const control = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: baseNavReceipt,
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(control.strict.status, "passed");
    assert.equal(control.legacy.status, "passed");
    assert.equal(control.verification.failureReasons.length, 0);

    // 1. Negative: skipped clicks (click_same_origin_link omitted -> legacy passes, strict fails).
    const skippedSteps = validNavSteps.filter((s) => !s.startsWith("click_same_origin_link:"));
    const skippedRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: {
        ...baseNavReceipt,
        journeySteps: skippedSteps.length,
        journeyLog: skippedSteps.join(" | "),
      },
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(skippedRes.legacy.status, "passed");
    assert.equal(skippedRes.strict.status, "failed");
    assert.equal(skippedRes.strict.inputOk, false);
    assert.ok(skippedRes.verification.failureReasons.some((r) => r.startsWith("skipped-click")));

    // 2. Negative: stale images (after.png pre-dates run start -> strict fails).
    const staleRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: baseNavReceipt,
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: staleAfterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(staleRes.legacy.status, "passed");
    assert.equal(staleRes.strict.status, "failed");
    assert.equal(staleRes.verification.afterCaptureValid, false);
    assert.ok(staleRes.verification.failureReasons.includes("stale-after-capture"));

    // 3. Negative: frozen page (URL changed, but after capture pixels identical to before capture).
    const frozenRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: baseNavReceipt,
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: beforeCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(frozenRes.legacy.status, "passed");
    assert.equal(frozenRes.strict.status, "failed");
    assert.equal(frozenRes.strict.navigationOk, false);
    assert.equal(frozenRes.strict.inputOk, false);
    assert.equal(frozenRes.verification.capturesDistinct, false);
    assert.ok(frozenRes.verification.failureReasons.some((r) => r.startsWith("frozen-page:")));

    // 4. Negative: early exit (clean exitCode=0, close_reason=timeout, 18/21 steps — Wave 8 loophole).
    const earlySteps = validNavSteps.slice(0, 18);
    const earlyRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: {
        ...baseNavReceipt,
        closeReason: "timeout",
        journeySteps: earlySteps.length,
        journeyLog: earlySteps.join(" | "),
      },
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(earlyRes.legacy.status, "passed");
    assert.equal(earlyRes.strict.status, "failed");
    assert.equal(earlyRes.verification.terminalCloseOk, false);
    assert.equal(earlyRes.verification.orderedStepsOk, false);
    assert.ok(earlyRes.verification.failureReasons.includes("early-exit-timeout"));
    assert.ok(earlyRes.verification.failureReasons.includes("incomplete-journey-steps:18/21"));

    // 5. Negative: wrong destination (disallowed origin + /404 destination).
    const wrongDestSteps = validNavSteps.map((s) =>
      s.startsWith("assert_url_changed:")
        ? "assert_url_changed:https://untrusted.example/phish"
        : s,
    );
    const wrongDestRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: {
        ...baseNavReceipt,
        journeyLog: wrongDestSteps.join(" | "),
      },
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(wrongDestRes.strict.status, "failed");
    assert.equal(wrongDestRes.verification.destinationStateOk, false);
    assert.ok(
      wrongDestRes.verification.failureReasons.some((r) =>
        r.startsWith("wrong-destination:origin-outside-allowed"),
      ),
    );

    const notFoundSteps = validNavSteps.map((s) =>
      s.startsWith("assert_url_changed:") ? "assert_url_changed:https://withaux.com/404" : s,
    );
    const notFoundRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: {
        ...baseNavReceipt,
        journeyLog: notFoundSteps.join(" | "),
      },
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(notFoundRes.strict.status, "failed");
    assert.ok(
      notFoundRes.verification.failureReasons.some((r) =>
        r.startsWith("wrong-destination:error-or-not-found"),
      ),
    );

    // 6. Negative: lost focus on text-input journey (focused control lost typed value).
    const wikiTranslated = translatePinnedJourneyToNativeScript(wiki, beforePath, afterPath);
    const validTextSteps = makePassingTextInputLog(beforePath, afterPath);
    const lostFocusSteps = validTextSteps.map((s) =>
      s.startsWith("assert_focused_value:") ? "assert_focused_value:" : s,
    );
    const wikiReceipt = parseNativeReceipt(
      [
        "events_handled=10",
        "navigations=1",
        "scripts_executed=4",
        "script_errors=0",
        "backing_scale=2",
        "frames_presented=10",
        "close_reason=user-closed",
        `journey_steps=${lostFocusSteps.length}`,
        `journey_log=${lostFocusSteps.join(" | ")}`,
        "final_url=https://www.wikipedia.org/",
        "visible_words=900",
        "scroll_y=0",
        "crashed=false",
        "error_page=false",
      ].join("\n"),
    );
    const lostFocusRes = classifyNativeJourneyStrict({
      spec: wiki,
      expectedSteps: wikiTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: wikiReceipt,
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: afterCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(lostFocusRes.legacy.status, "passed");
    assert.equal(lostFocusRes.strict.status, "failed");
    assert.equal(lostFocusRes.strict.inputOk, false);
    assert.ok(
      lostFocusRes.verification.failureReasons.includes("lost-focus:focused-value-mismatch"),
    );

    // 7. Negative: chrome-only repaint cannot mask a frozen web viewport below the 78pt chrome bar.
    const chromeOnlyPath = join(dir, "chrome-only.png");
    writeTestPng(chromeOnlyPath, 360, 260, "chrome-only-diff");
    const chromeOnlyCap = inspectPngCapture(chromeOnlyPath, 320, 240, runStarted);
    assert.equal(chromeOnlyCap.valid, true);
    const chromeOnlyRes = classifyNativeJourneyStrict({
      spec: withaux,
      expectedSteps: navTranslated.expectedSteps,
      exitCode: 0,
      signal: null,
      timedOut: false,
      receipt: baseNavReceipt,
      stderr: "",
      beforeCapture: beforeCap,
      afterCapture: chromeOnlyCap,
      legacyScreenshotsValid: true,
    });
    assert.equal(chromeOnlyRes.strict.status, "failed");
    assert.equal(chromeOnlyRes.verification.capturesDistinct, false);
    assert.ok(
      chromeOnlyRes.verification.failureReasons.some((r) =>
        r.startsWith("frozen-page:insufficient-viewport-change"),
      ),
    );

    // 8. Negative: genuine engine failure on cloudflare.com classifies as failed, NOT blocked-external.
    const cloudflareSpec = manifest.journeys.find((j) => j.id === "cloudflare-com");
    assert.ok(cloudflareSpec);
    const cfTranslated = translatePinnedJourneyToNativeScript(cloudflareSpec, beforePath, afterPath);
    const cfEarlyReceipt = parseNativeReceipt(
      [
        "events_handled=0",
        "navigations=1",
        "scripts_executed=2",
        "script_errors=0",
        "backing_scale=2",
        "frames_presented=5",
        "close_reason=timeout",
        "journey_steps=8",
        "journey_log=click_omnibox | type:https://cloudflare.com | key:Enter | wait_idle:ok | assert_no_error_page:ok | assert_origin_allowed:https://www.cloudflare.com | assert_visible_words:500>=10 | save_url:https://www.cloudflare.com/",
        "final_url=https://www.cloudflare.com/",
        "visible_words=500",
        "crashed=false",
        "error_page=false",
      ].join("\n"),
    );
    const cfRes = classifyNativeJourneyStrict({
      spec: cloudflareSpec,
      expectedSteps: cfTranslated.expectedSteps,
      exitCode: 1,
      signal: null,
      timedOut: false,
      receipt: cfEarlyReceipt,
      stderr: "click_same_origin_link found no visible safe same-origin link on https://www.cloudflare.com/",
      beforeCapture: beforeCap,
      afterCapture: beforeCap,
      legacyScreenshotsValid: false,
    });
    assert.equal(cfRes.strict.status, "failed");
    assert.notEqual(cfRes.strict.status, "blocked-external");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("v3-strict schema @2 dual-scoring report, failure artifact preservation, and .app resolution work cleanly", () => {
  const dir = mkdtempSync(join(tmpdir(), "aux-strict-artifacts-"));
  try {
    // 1. Failure/timeout artifacts persist script, stdout, stderr, and receipt.json.
    const artDir = join(dir, "artifacts", "001-withaux-com");
    const saved = writeJourneyArtifacts(artDir, "click_omnibox\nclose\n", "close_reason=timeout\n", "timed out", {
      id: "withaux-com",
      url: "https://withaux.com",
      inputKind: "navigate-same-origin-link",
      exitCode: null,
      signal: "SIGKILL",
      timedOut: true,
      elapsedMs: 115_000,
      receipt: parseNativeReceipt("close_reason=timeout\n"),
      beforeCapture: {
        valid: false,
        stale: false,
        reason: "missing-file",
        width: 0,
        height: 0,
        fileBytes: 0,
        uniqueColors: 0,
        nonDominantRatio: 0,
        contentHash: "",
      },
      afterCapture: {
        valid: false,
        stale: false,
        reason: "missing-file",
        width: 0,
        height: 0,
        fileBytes: 0,
        uniqueColors: 0,
        nonDominantRatio: 0,
        contentHash: "",
      },
      legacy: { status: "failed", renderOk: false, navigationOk: false, inputOk: false, detail: "process-timeout" },
      strict: { status: "failed", renderOk: false, navigationOk: false, inputOk: false, detail: "process-timeout" },
      verification: {
        legacyStatus: "failed",
        strictStatus: "failed",
        closeReason: "timeout",
        framesPresented: 0,
        expectedStepCount: 21,
        observedStepCount: 0,
        orderedStepsOk: false,
        terminalCloseOk: false,
        taskAssertionsOk: false,
        destinationStateOk: false,
        beforeCaptureValid: false,
        afterCaptureValid: false,
        capturesDistinct: false,
        pixelDiffRatio: 0,
        failureReasons: ["process-timeout"],
        artifactDir: artDir,
      },
    });
    assert.equal(readFileSync(saved.stdoutPath, "utf8"), "close_reason=timeout\n");
    assert.equal(readFileSync(saved.stderrPath, "utf8"), "timed out");
    assert.ok(readFileSync(saved.receiptPath, "utf8").includes("\"process-timeout\""));

    // 2. `.app` bundle resolution locates Contents/MacOS/Aux Engine Preview.
    const fakeApp = join(dir, "Aux Engine Preview.app");
    const fakeBin = join(fakeApp, "Contents", "MacOS", "Aux Engine Preview");
    mkdirSync(join(fakeApp, "Contents", "MacOS"), { recursive: true });
    writeFileSync(fakeBin, "#!/bin/sh\n");
    assert.equal(resolveAeShellBinary(dir, fakeApp), fakeBin);

    // 3. Versioned `@2` report validates and reports dual legacy vs strict summaries.
    const v3Report = parseNativeJourneyReport({
      schema: NATIVE_JOURNEY_REPORT_SCHEMA_V3,
      scoringVersion: NATIVE_SCORING_STRICT,
      legacyScoringVersion: NATIVE_SCORING_LEGACY,
      runLabel: "moonshot02-b-strict-check",
      generatedAt: "2026-12-16T08:00:00.000Z",
      engineSha: "eecc44525fa97e87ac8515e5b01b7dd6465a149c",
      shellTarget: "Aux Engine Preview.app",
      chromeVersion: "160.0.8195.7",
      binaryIdentity: {
        targetLabel: "Aux Engine Preview.app",
        binarySha256: "3da45d6cb65847a7ce987e25ea6f0c9b04de81aa25dd9710390a13598ff76a77",
        machoUuid: "126DF7D7-54FE-35B8-B681-B67201557E12",
      },
      viewport: { width: 1120, height: 760, dpr: 2 },
      journeys: [
        {
          id: "withaux-com",
          url: "https://withaux.com",
          priority: true,
          status: "passed",
          renderOk: true,
          scriptsExecuted: 25,
          scriptErrors: 0,
          navigationOk: true,
          inputOk: true,
          crashed: false,
          timedOut: false,
          elapsedMs: 12000,
          detail: "strict-ok",
          strictVerification: {
            legacyStatus: "passed",
            strictStatus: "passed",
            closeReason: "user-closed",
            framesPresented: 12,
            expectedStepCount: 21,
            observedStepCount: 21,
            orderedStepsOk: true,
            terminalCloseOk: true,
            taskAssertionsOk: true,
            destinationStateOk: true,
            beforeCaptureValid: true,
            afterCaptureValid: true,
            capturesDistinct: true,
            pixelDiffRatio: 0.42,
            failureReasons: [],
            artifactDir: "",
          },
        },
        {
          id: "supabase-com",
          url: "https://supabase.com",
          priority: false,
          status: "failed",
          renderOk: true,
          scriptsExecuted: 10,
          scriptErrors: 0,
          navigationOk: true,
          inputOk: false,
          crashed: false,
          timedOut: true,
          elapsedMs: 92500,
          detail: "early-exit-timeout",
          strictVerification: {
            legacyStatus: "passed",
            strictStatus: "failed",
            closeReason: "timeout",
            framesPresented: 8,
            expectedStepCount: 21,
            observedStepCount: 18,
            orderedStepsOk: false,
            terminalCloseOk: false,
            taskAssertionsOk: true,
            destinationStateOk: true,
            beforeCaptureValid: true,
            afterCaptureValid: true,
            capturesDistinct: true,
            pixelDiffRatio: 0.25,
            failureReasons: ["early-exit-timeout", "incomplete-journey-steps:18/21"],
            artifactDir: "",
          },
        },
      ],
    });
    const dual = summarizeNativeJourneyDual(v3Report.journeys);
    assert.equal(v3Report.schema, NATIVE_JOURNEY_REPORT_SCHEMA_V3);
    assert.equal(dual.legacy.allPassed, 2);
    assert.equal(dual.strict.allPassed, 1);
    assert.equal(dual.harnessCorrections.legacyPassedStrictFailed, 1);
    assert.deepEqual(dual.harnessCorrections.legacyPassedStrictFailedIds, ["supabase-com"]);
    assert.equal(dual.harnessCorrections.deltaPassed, -1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("historical Wave 6, Wave 7, and Wave 8 native reports stay immutable and audit exact early-exit loophole counts", () => {
  const manifest = loadJourneyManifest(join(evidenceDir, "journeys-100.json"));

  const w6Audit = auditHistoricalNativeReport(
    loadNativeJourneyReport(join(evidenceDir, "native-journeys-pinned12-wave6-2026-12-15.json")),
    manifest.journeys,
  );
  assert.equal(w6Audit.legacySummary.allPassed, 7);
  assert.equal(w6Audit.strictSummary.allPassed, 6);
  assert.deepEqual(w6Audit.harnessCorrections.legacyPassedStrictFailedIds, [
    "github-rust-lang-rust",
  ]);

  const w7Audit = auditHistoricalNativeReport(
    loadNativeJourneyReport(join(evidenceDir, "native-journeys-wave7-2026-12-15.json")),
    manifest.journeys,
  );
  assert.equal(w7Audit.legacySummary.allPassed, 23);
  assert.equal(w7Audit.strictSummary.allPassed, 18);
  assert.deepEqual(w7Audit.harnessCorrections.legacyPassedStrictFailedIds, [
    "withaux-com",
    "supabase-com",
    "nuxt-com",
    "css-tricks-com",
    "ui-shadcn-com",
  ]);

  const w8Audit = auditHistoricalNativeReport(
    loadNativeJourneyReport(join(evidenceDir, "native-journeys-100-wave8-2026-12-15.json")),
    manifest.journeys,
  );
  assert.equal(w8Audit.legacySummary.allPassed, 42);
  assert.equal(w8Audit.strictSummary.allPassed, 39);
  assert.deepEqual(w8Audit.harnessCorrections.legacyPassedStrictFailedIds, [
    "supabase-com",
    "nuxt-com",
    "substack-com",
  ]);
});

test("Moonshot 02 Node B v3-strict 100-site native baseline preserves dual-scoring, binary provenance, and zero-crash integrity", () => {
  const nodeBSha = "eecc44525fa97e87ac8515e5b01b7dd6465a149c";
  const report = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-100-moonshot02-b-2026-12-16.json"),
  );
  assert.equal(report.schema, NATIVE_JOURNEY_REPORT_SCHEMA_V3);
  assert.equal(report.scoringVersion, NATIVE_SCORING_STRICT);
  assert.equal(report.legacyScoringVersion, NATIVE_SCORING_LEGACY);
  assert.equal(report.engineSha, nodeBSha);
  assert.equal(report.chromeVersion, "160.0.8195.7");
  assert.equal(
    report.binaryIdentity?.binarySha256,
    "3da45d6cb65847a7ce987e25ea6f0c9b04de81aa25dd9710390a13598ff76a77",
  );
  assert.equal(report.binaryIdentity?.machoUuid, "126DF7D7-54FE-35B8-B681-B67201557E12");

  const dual = summarizeNativeJourneyDual(report.journeys);
  assert.equal(dual.strict.allDenominator, 100);
  assert.equal(dual.strict.allPassed, 49);
  assert.equal(dual.strict.allFailed, 43);
  assert.equal(dual.strict.allBlockedExternal, 8);
  assert.equal(dual.strict.matchedReachableDenominator, 92);
  assert.equal(dual.strict.crashes, 0);
  assert.equal(dual.legacy.allPassed, 50);
  assert.equal(dual.harnessCorrections.legacyPassedStrictFailed, 1);
  assert.deepEqual(dual.harnessCorrections.legacyPassedStrictFailedIds, ["bbc-com"]);

  // Confirm all 5 historical probe groups are present and accounted for.
  const byId = new Map(report.journeys.map((j) => [j.id, j]));
  assert.equal(byId.get("apple-com")?.status, "passed");
  assert.equal(byId.get("vercel-com")?.status, "passed");
  assert.equal(byId.get("withaux-com")?.status, "passed");
  assert.equal(byId.get("developer-mozilla-org")?.status, "passed");
  assert.equal(byId.get("wikipedia-org")?.status, "passed");

  const w8Raw = readJsonObject(join(evidenceDir, "wave8-100-2026-12-15.json"));
  const overlap = computeNativeHeadlessOverlap(report, w8Raw);
  assert.equal(overlap.nativePassed, 49);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 39);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 7);
});

test("Moonshot 02 Checkpoint 1 (moonshot02-r1 at ecb2f496f) preserves strict native, headless dual-series, and binary provenance integrity", () => {
  const r1Sha = "ecb2f496f5eaa2733dcce825bb00b642a4790249";
  const r1Headless = readJsonObject(join(evidenceDir, "moonshot02-r1-100-2026-12-16.json"));
  assert.equal(asString(r1Headless.engineSha, "r1.engineSha"), r1Sha);
  assert.equal(asString(r1Headless.chromeVersion, "r1.chromeVersion"), "160.0.8195.7");
  const r1Dual = rescoreCompactEvidence(r1Headless);
  assert.equal(r1Dual.legacyRecomputedMatchesStored, true);
  assert.equal(r1Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(r1Dual.taskBasedMetrics.allSites.meaningfulDesktop, 79);
  assert.equal(r1Dual.taskBasedMetrics.allSites.recognizableDesktop, 65);
  assert.equal(r1Dual.taskBasedMetrics.allSites.strongFidelityDesktop, 46);
  assert.equal(r1Dual.taskBasedMetrics.priority.strongFidelityDesktop, 8);

  const r1Native = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-100-moonshot02-r1-2026-12-16.json"),
  );
  assert.equal(r1Native.schema, NATIVE_JOURNEY_REPORT_SCHEMA_V3);
  assert.equal(r1Native.engineSha, r1Sha);
  assert.equal(r1Native.chromeVersion, "160.0.8195.7");
  assert.equal(
    r1Native.binaryIdentity?.binarySha256,
    "8ffdb45e38852e7c604861bac3fc2091cf364d0a7df4eb1db5064fe1e81b1051",
  );
  assert.equal(r1Native.binaryIdentity?.machoUuid, "6148482A-5751-3A32-838A-E65C3C3013CE");

  const dual = summarizeNativeJourneyDual(r1Native.journeys);
  assert.equal(dual.strict.allDenominator, 100);
  assert.equal(dual.strict.allPassed, 71);
  assert.equal(dual.strict.allFailed, 21);
  assert.equal(dual.strict.allBlockedExternal, 8);
  assert.equal(dual.strict.matchedReachableDenominator, 92);
  assert.equal(dual.strict.crashes, 0);
  assert.equal(dual.legacy.allPassed, 71);
  assert.equal(dual.harnessCorrections.legacyPassedStrictFailed, 0);

  const overlap = computeNativeHeadlessOverlap(r1Native, r1Headless);
  assert.equal(overlap.nativePassed, 71);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 55);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 11);
});

test("CDP oracle disconnect detector and single-flight recovery restart Chrome once and resume mid-run", async () => {
  assert.equal(isCdpTransportError("CDP session disconnected"), true);
  assert.equal(isCdpTransportError("CDP Target.createBrowserContext timed out after 15000ms"), true);
  assert.equal(isCdpTransportError("WebSocket error connecting to CDP ws://127.0.0.1:9222"), true);
  assert.equal(isCdpTransportError("Chrome exited early (1/SIGKILL)"), true);
  assert.equal(isCdpTransportError("HTTP 403 Forbidden"), false);
  assert.equal(isCdpTransportError("net::ERR_NAME_NOT_RESOLVED"), false);

  let connected = false;
  let restartCalls = 0;
  let restartInFlight: Promise<void> | null = null;
  let generation = 1;

  const recoverOnce = async (failedGen: number): Promise<void> => {
    if (generation !== failedGen) return;
    if (restartInFlight) {
      await restartInFlight;
      return;
    }
    restartInFlight = (async () => {
      restartCalls++;
      await new Promise((done) => setTimeout(done, 15));
      connected = true;
      generation++;
    })();
    try {
      await restartInFlight;
    } finally {
      restartInFlight = null;
    }
  };

  // Simulate 3 concurrent live-lab workers hitting a mid-run Chrome CDP disconnect simultaneously.
  const workers = [1, 2, 3].map((siteIdx) => {
    let seenGen = generation;
    return runWithSingleFlightRecovery(
      async () => {
        seenGen = generation;
        if (!connected) {
          return { siteIdx, httpStatus: 0, error: "CDP session disconnected", ok: false };
        }
        return { siteIdx, httpStatus: 200, error: "", ok: true };
      },
      (res) => res.httpStatus === 0 && isCdpTransportError(res.error),
      async () => {
        await recoverOnce(seenGen);
      },
    );
  });

  const settled = await Promise.all(workers);
  assert.equal(restartCalls, 1, "concurrent disconnects must coalesce into a single Chrome restart");
  assert.deepEqual(
    settled.map((r) => r.ok),
    [true, true, true],
  );
  assert.deepEqual(
    settled.map((r) => r.httpStatus),
    [200, 200, 200],
  );
});

test("Moonshot 02 Checkpoint 3 (moonshot02-r3 at 01526c8a0) preserves strict native, headless dual-series, and binary provenance integrity", () => {
  const r3Sha = "01526c8a0b333507be9c284a82be992d214b27e9";
  const r3Headless = readJsonObject(join(evidenceDir, "moonshot02-r3-100-2026-12-16.json"));
  assert.equal(asString(r3Headless.engineSha, "r3.engineSha"), r3Sha);
  assert.equal(asString(r3Headless.chromeVersion, "r3.chromeVersion"), "160.0.8195.7");
  const r3Dual = rescoreCompactEvidence(r3Headless);
  assert.equal(r3Dual.legacyRecomputedMatchesStored, true);
  assert.equal(r3Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(r3Dual.taskBasedMetrics.allSites.meaningfulDesktop, 80);
  assert.equal(r3Dual.taskBasedMetrics.allSites.recognizableDesktop, 67);
  assert.equal(r3Dual.taskBasedMetrics.allSites.strongFidelityDesktop, 47);
  assert.equal(r3Dual.taskBasedMetrics.priority.strongFidelityDesktop, 9);

  const r3Native = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-100-moonshot02-r3-2026-12-16.json"),
  );
  assert.equal(r3Native.schema, NATIVE_JOURNEY_REPORT_SCHEMA_V3);
  assert.equal(r3Native.engineSha, r3Sha);
  assert.equal(r3Native.chromeVersion, "160.0.8195.7");
  assert.equal(
    r3Native.binaryIdentity?.binarySha256,
    "d589bef35f313af10938b713446f4a33af79f7a01cf6c3fd322b7b2b9ff090f6",
  );
  assert.equal(r3Native.binaryIdentity?.machoUuid, "97B43CE3-943B-3BBE-823D-BD2ACAB0FB9D");

  const dual = summarizeNativeJourneyDual(r3Native.journeys);
  assert.equal(dual.strict.allDenominator, 100);
  assert.equal(dual.strict.allPassed, 68);
  assert.equal(dual.strict.allFailed, 23);
  assert.equal(dual.strict.allBlockedExternal, 9);
  assert.equal(dual.strict.matchedReachableDenominator, 91);
  assert.equal(dual.strict.crashes, 0);
  assert.equal(dual.legacy.allPassed, 72);
  assert.equal(dual.harnessCorrections.legacyPassedStrictFailed, 4);
  assert.deepEqual(dual.harnessCorrections.legacyPassedStrictFailedIds, [
    "react-dev",
    "doc-rust-lang-book",
    "typescriptlang-org",
    "nuxt-com",
  ]);
});

test("Moonshot 02 Final RC2 (moonshot02-rc2 at 63f3e5bc8) preserves strict native, headless dual-series, same-SHA overlap, 5 probes, and binary provenance integrity", () => {
  const rc2Sha = "63f3e5bc8283b8e5c60413a01ddf710440bf290f";
  const rc2Headless = readJsonObject(join(evidenceDir, "moonshot02-rc2-100-2026-12-17.json"));
  assert.equal(asString(rc2Headless.engineSha, "rc2.engineSha"), rc2Sha);
  assert.equal(asString(rc2Headless.chromeVersion, "rc2.chromeVersion"), "160.0.8195.7");
  const rc2Dual = rescoreCompactEvidence(rc2Headless);
  assert.equal(rc2Dual.legacyRecomputedMatchesStored, true);
  assert.equal(rc2Dual.taskBasedMetrics.allSites.denominator, 100);
  assert.equal(rc2Dual.taskBasedMetrics.allSites.meaningfulDesktop, 80);
  assert.equal(rc2Dual.taskBasedMetrics.allSites.recognizableDesktop, 68);
  assert.equal(rc2Dual.taskBasedMetrics.allSites.strongFidelityDesktop, 48);
  assert.equal(rc2Dual.taskBasedMetrics.priority.strongFidelityDesktop, 10);

  const rc2Native = loadNativeJourneyReport(
    join(evidenceDir, "native-journeys-100-moonshot02-rc2-run1-2026-12-17.json"),
  );
  assert.equal(rc2Native.schema, NATIVE_JOURNEY_REPORT_SCHEMA_V3);
  assert.equal(rc2Native.engineSha, rc2Sha);
  assert.equal(rc2Native.chromeVersion, "160.0.8195.7");
  assert.equal(
    rc2Native.binaryIdentity?.binarySha256,
    "277dee8967a40c18f93057ed85730197a4ea6792170b7c62ad82344ff17b0ad3",
  );
  assert.equal(rc2Native.binaryIdentity?.machoUuid, "89429F41-0460-357E-B686-1A1ADB37D226");

  const dual = summarizeNativeJourneyDual(rc2Native.journeys);
  assert.equal(dual.strict.allDenominator, 100);
  assert.equal(dual.strict.allPassed, 74);
  assert.equal(dual.strict.allFailed, 15);
  assert.equal(dual.strict.allBlockedExternal, 11);
  assert.equal(dual.strict.matchedReachableDenominator, 89);
  assert.equal(dual.strict.crashes, 0);
  assert.equal(dual.strict.timeouts, 0);
  assert.equal(dual.legacy.allPassed, 77);
  assert.equal(dual.harnessCorrections.legacyPassedStrictFailed, 3);
  assert.deepEqual(dual.harnessCorrections.legacyPassedStrictFailedIds, [
    "react-dev",
    "notion-com",
    "supabase-com",
  ]);

  const byId = new Map(rc2Native.journeys.map((j) => [j.id, j]));
  for (const probeId of [
    "withaux-com",
    "apple-com",
    "stripe-com",
    "vercel-com",
    "tailwindcss-com",
  ]) {
    assert.equal(byId.get(probeId)?.status, "passed", `probe ${probeId} must pass strict native`);
  }
  assert.equal(
    rc2Native.journeys.filter((j) => j.priority && j.status === "passed").length,
    16,
  );

  const overlap = computeNativeHeadlessOverlap(rc2Native, rc2Headless);
  assert.equal(overlap.headlessRecognizableDesktop, 68);
  assert.equal(overlap.nativePassedOnRecognizableDesktop, 60);
  assert.equal(overlap.nativePassedOnPriorityRecognizableDesktop, 11);
});
