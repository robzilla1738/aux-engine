// Verification tests for verbatim legacy v1 scoring, versioned v2 task-based scoring,
// and the pinned 100-site journey manifest.

import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

import { detectChallengeUrl } from "./cdp-oracle.ts";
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
  mergeResumedJourneys,
  parseBatchSpec,
  parseNativeReceipt,
  selectJourneysForRun,
  translatePinnedJourneyToNativeScript,
} from "./native-journey-lab.ts";
import {
  computeNativeHeadlessOverlap,
  loadNativeJourneyReport,
  NATIVE_JOURNEY_REPORT_SCHEMA,
  parseNativeJourneyReport,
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
