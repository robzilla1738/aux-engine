// Reproducible Real-World Compatibility Laboratory runner.
// Captures Aux Engine vs Chrome for Testing at desktop (1280x800) and narrow (390x844),
// computes honest multi-metric scores, writes dated evidence JSON + local HTML dashboard.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import {
  makeCorpus,
  makeCounts,
  makeSelection,
  nowRfc3339Utc,
  probeGit,
  sha256File,
  writeReceiptForFile,
  type ReceiptCounts,
} from "../evidence/receipt.ts";
import { resolveAuxHeadlessBinary, runAuxRender } from "./aux-runner.ts";
import { ChromeOracle, resolveChromeForTestingBinary } from "./cdp-oracle.ts";
import { generateDashboardHtml, loadBaselineComparison } from "./dashboard.ts";
import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  parseJsonValue,
} from "./json-schema.ts";
import { compareImages, decodePng, type PixelComparison } from "./png-codec.ts";
import {
  buildRootCauseClusters,
  evaluateSite,
  evaluateViewport,
  summarizeCorpus,
  type CorpusSite,
  type SiteEvaluation,
  type ViewportEvaluation,
  type ViewportSpec,
} from "./scoring.ts";
import {
  buildDualSeriesFromLive,
  LEGACY_SCORING_VERSION,
  TASK_SCORING_VERSION,
} from "./task-scoring.ts";

interface LoadedCorpus {
  version: string;
  viewports: ViewportSpec[];
  sites: CorpusSite[];
}

interface CliOptions {
  corpusPath: string;
  priorityOnly: boolean;
  siteFilter: Set<string> | null;
  outDir: string;
  saveEvidencePath: string;
  comparePath: string;
  timeoutMs: number;
  concurrency: number;
  runLabel: string;
}

function loadCorpus(path: string): LoadedCorpus {
  const root = asObject(parseJsonValue(readFileSync(path, "utf8"), "corpus"), "corpus");
  const version = asString(root.version, "corpus.version");
  const rawViewports = asArray(root.viewports, "corpus.viewports");
  const viewports: ViewportSpec[] = rawViewports.map((entry) => {
    const obj = asObject(entry, "viewport");
    return {
      name: asString(obj.name, "viewport.name"),
      width: asNumber(obj.width, "viewport.width"),
      height: asNumber(obj.height, "viewport.height"),
      dpr: asNumber(obj.dpr, "viewport.dpr"),
    };
  });
  const rawSites = asArray(root.sites, "corpus.sites");
  const sites: CorpusSite[] = rawSites.map((entry) => {
    const obj = asObject(entry, "site");
    return {
      rank: asNumber(obj.rank, "site.rank"),
      id: asString(obj.id, "site.id"),
      url: asString(obj.url, "site.url"),
      priority: asBoolean(obj.priority, "site.priority"),
      category: asString(obj.category, "site.category"),
      tags: asArray(obj.tags, "site.tags").map((t) => asString(t, "site.tag")),
      interactiveProbe: asString(obj.interactiveProbe, "site.interactiveProbe"),
    };
  });
  return { version, viewports, sites };
}

function parseCli(repoRoot: string): CliOptions {
  const args = process.argv.slice(2);
  let corpusPath = join(repoRoot, "evidence/compat-lab/corpus-100.json");
  let priorityOnly = false;
  let siteFilter: Set<string> | null = null;
  let runLabel = `run-${new Date().toISOString().replaceAll(":", "-").slice(0, 19)}`;
  let outDir = "";
  let saveEvidencePath = "";
  let comparePath = "";
  let timeoutMs = 35_000;
  let concurrency = 3;

  for (let i = 0; i < args.length; i++) {
    const flag = args[i];
    if (flag === "--corpus" && i + 1 < args.length) {
      corpusPath = resolve(args[++i]);
    } else if (flag === "--priority-only") {
      priorityOnly = true;
    } else if (flag === "--sites" && i + 1 < args.length) {
      siteFilter = new Set(args[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (flag === "--out-dir" && i + 1 < args.length) {
      outDir = resolve(args[++i]);
    } else if (flag === "--save-evidence" && i + 1 < args.length) {
      saveEvidencePath = resolve(args[++i]);
    } else if (flag === "--compare" && i + 1 < args.length) {
      comparePath = resolve(args[++i]);
    } else if (flag === "--timeout-ms" && i + 1 < args.length) {
      timeoutMs = Number(args[++i]);
    } else if (flag === "--concurrency" && i + 1 < args.length) {
      concurrency = Math.max(1, Math.min(8, Number(args[++i])));
    } else if (flag === "--label" && i + 1 < args.length) {
      runLabel = args[++i];
    } else {
      throw new Error(`Unknown or incomplete option: ${flag}`);
    }
  }

  if (!outDir) {
    const baseTarget = process.env.CARGO_TARGET_DIR
      ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
      : join(repoRoot, "target-compat-lab");
    outDir = join(baseTarget, "runs", runLabel);
  }
  return {
    corpusPath,
    priorityOnly,
    siteFilter,
    outDir,
    saveEvidencePath,
    comparePath,
    timeoutMs,
    concurrency,
    runLabel,
  };
}

async function runViewportPair(
  oracle: ChromeOracle,
  auxBin: string,
  site: CorpusSite,
  vp: ViewportSpec,
  siteDir: string,
  timeoutMs: number,
): Promise<ViewportEvaluation> {
  const prefix = join(siteDir, vp.name);
  const chromePng = `${prefix}.chrome.png`;
  const auxPng = `${prefix}.aux.png`;
  const auxReport = `${prefix}.aux.json`;
  const heatmapPng = `${prefix}.diff.png`;

  const [chrome, aux] = await Promise.all([
    oracle.capturePage(site.url, vp.width, vp.height, chromePng, Math.min(25_000, timeoutMs)),
    runAuxRender(auxBin, site.url, vp.width, vp.height, auxPng, auxReport, timeoutMs),
  ]);

  let comparison: PixelComparison | null = null;
  let savedHeatmapPath = "";
  if (chrome.ok && aux.ok && existsSync(chromePng) && existsSync(auxPng)) {
    try {
      const refImg = decodePng(readFileSync(chromePng));
      const actImg = decodePng(readFileSync(auxPng));
      comparison = compareImages(actImg, refImg, true);
      if (comparison.heatmapPng) {
        writeFileSync(heatmapPng, comparison.heatmapPng);
        savedHeatmapPath = heatmapPng;
      }
    } catch {
      comparison = null;
    }
  }

  return evaluateViewport(vp, chrome, aux, comparison, savedHeatmapPath);
}

function readEngineSha(repoRoot: string): string {
  try {
    return execFileSync("git", ["rev-parse", "HEAD"], {
      cwd: repoRoot,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return "unknown";
  }
}

function buildCompactEvidence(
  runLabel: string,
  generatedAt: string,
  engineSha: string,
  corpusVersion: string,
  chromeVersion: string,
  results: SiteEvaluation[],
) {
  const dual = buildDualSeriesFromLive(results);
  const metrics = dual.legacyMetrics;
  const clusters = buildRootCauseClusters(results);

  const compactSites = results.map((r) => ({
    rank: r.site.rank,
    id: r.site.id,
    url: r.site.url,
    priority: r.site.priority,
    category: r.site.category,
    overallStatus: r.overallStatus,
    primaryRootCauseBucket: r.primaryRootCauseBucket,
    primaryRootCauseDetail: r.primaryRootCauseDetail,
    combinedVisualFidelity: r.combinedVisualFidelity,
    desktop: {
      networkAvailable: r.desktop.networkAvailable,
      botChallengeOrAuthWall: r.desktop.botChallengeOrAuthWall,
      auxPngProduced: r.desktop.auxPngProduced,
      meaningfulRender: r.desktop.meaningfulRender,
      meaningfulRejectReason: r.desktop.meaningfulRejectReason,
      recognizablyCorrect: r.desktop.recognizablyCorrect,
      visualFidelityScore: r.desktop.visualFidelityScore,
      interactiveUsability: r.desktop.interactiveUsability,
      chromeHttpStatus: r.desktop.chrome.httpStatus,
      chromeFinalUrl: r.desktop.chrome.finalUrl,
      chromeWordCount: r.desktop.chrome.wordCount,
      chromeJsExceptions: r.desktop.chrome.jsExceptions.length,
      chromeFailedResources: r.desktop.chrome.failedResources.length,
      chromeElapsedMs: r.desktop.chrome.elapsedMs,
      chromeLinksCount: r.desktop.chrome.interactiveLinksCount,
      chromeControlsCount: r.desktop.chrome.interactiveControlsCount,
      chromeScrollWorked: r.desktop.chrome.chromeScrollWorked,
      chromeFocusWorked: r.desktop.chrome.chromeFocusWorked,
      auxOk: r.desktop.aux.ok,
      auxElapsedMs: r.desktop.aux.elapsedMs,
      auxFailureCategory: r.desktop.aux.failureCategory,
      auxFailureSignature: r.desktop.aux.failureSignature,
      auxTelemetry: r.desktop.aux.telemetry,
      auxInteractionProbe: r.desktop.aux.telemetry?.interactionProbe ?? null,
      ssim: r.desktop.comparison ? Number(r.desktop.comparison.ssim.toFixed(4)) : null,
      edgeSimilarity: r.desktop.comparison ? Number(r.desktop.comparison.edgeSimilarity.toFixed(4)) : null,
      quadrantCoverageRatio: r.desktop.comparison
        ? Number(r.desktop.comparison.quadrantCoverageRatio.toFixed(4))
        : null,
      nonBgRatioAux: r.desktop.comparison
        ? Number(r.desktop.comparison.actualStats.nonBgRatio.toFixed(4))
        : null,
      nonBgRatioChrome: r.desktop.comparison
        ? Number(r.desktop.comparison.referenceStats.nonBgRatio.toFixed(4))
        : null,
    },
    narrow: {
      auxPngProduced: r.narrow.auxPngProduced,
      meaningfulRender: r.narrow.meaningfulRender,
      meaningfulRejectReason: r.narrow.meaningfulRejectReason,
      recognizablyCorrect: r.narrow.recognizablyCorrect,
      visualFidelityScore: r.narrow.visualFidelityScore,
      auxFailureCategory: r.narrow.aux.failureCategory,
      auxFailureSignature: r.narrow.aux.failureSignature,
      ssim: r.narrow.comparison ? Number(r.narrow.comparison.ssim.toFixed(4)) : null,
    },
  }));

  return {
    schema: "aux-engine/compat-lab-report@1",
    runLabel,
    generatedAt,
    engineSha,
    corpusVersion,
    chromeVersion,
    scoringVersions: {
      legacy: LEGACY_SCORING_VERSION,
      taskBased: TASK_SCORING_VERSION,
    },
    metrics,
    taskBasedMetrics: dual.taskBasedMetrics,
    rootCauseClusters: clusters,
    sites: compactSites,
  };
}

export function countSiteResults(results: SiteEvaluation[]): ReceiptCounts {
  let pass = 0;
  let fail = 0;
  let crash = 0;
  let timeout = 0;
  let skip = 0;
  for (const r of results) {
    if (r.desktop.aux.crashed || r.narrow.aux.crashed) crash++;
    else if (r.desktop.aux.timedOut || r.narrow.aux.timedOut) timeout++;
    else if (r.overallStatus === "challenge-blocked") skip++;
    else if (r.overallStatus === "recognizably-correct") pass++;
    else fail++;
  }
  return makeCounts({ pass, fail, crash, timeout, skip });
}

async function main(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const gitState = probeGit(repoRoot);
  const startedAt = nowRfc3339Utc();
  const opts = parseCli(repoRoot);
  const corpus = loadCorpus(opts.corpusPath);
  const desktopVp = corpus.viewports.find((v) => v.name === "desktop");
  const narrowVp = corpus.viewports.find((v) => v.name === "narrow");
  if (!desktopVp || !narrowVp) {
    throw new Error("Corpus must define 'desktop' and 'narrow' viewports");
  }

  let selectedSites = corpus.sites;
  if (opts.priorityOnly) {
    selectedSites = selectedSites.filter((s) => s.priority);
  }
  if (opts.siteFilter) {
    selectedSites = selectedSites.filter((s) => opts.siteFilter?.has(s.id) || opts.siteFilter?.has(s.url));
  }
  if (selectedSites.length === 0) {
    throw new Error("No corpus sites matched selection");
  }

  const auxBin = resolveAuxHeadlessBinary(repoRoot);
  const chromeInfo = resolveChromeForTestingBinary(repoRoot);
  const profileDir = join(opts.outDir, ".chrome-profile");
  const artifactsDir = join(opts.outDir, "sites");
  mkdirSync(artifactsDir, { recursive: true });

  console.log(
    `live-lab: ${selectedSites.length} sites (concurrency=${opts.concurrency}, timeout=${opts.timeoutMs}ms) | ` +
      `Chrome ${chromeInfo.version} | Aux ${auxBin}`,
  );
  const oracle = new ChromeOracle(chromeInfo.binaryPath, profileDir);
  await oracle.start();

  const orderedResults = Array.from<SiteEvaluation | null>({ length: selectedSites.length }).fill(null);
  let nextIndex = 0;
  let completed = 0;

  const workerLoop = async (): Promise<void> => {
    const idx = nextIndex++;
    if (idx >= selectedSites.length) return;
    const site = selectedSites[idx];
    const siteDir = join(artifactsDir, `${String(site.rank).padStart(3, "0")}-${site.id}`);
    mkdirSync(siteDir, { recursive: true });

    const [desktop, narrow] = await Promise.all([
      runViewportPair(oracle, auxBin, site, desktopVp, siteDir, opts.timeoutMs),
      runViewportPair(oracle, auxBin, site, narrowVp, siteDir, opts.timeoutMs),
    ]);
    const evaluation = evaluateSite(site, desktop, narrow);
    orderedResults[idx] = evaluation;
    completed++;

    console.log(
      `[${completed}/${selectedSites.length}] #${site.rank} ${site.id} -> ${evaluation.overallStatus} ` +
        `(meaningful=${desktop.meaningfulRender}/${narrow.meaningfulRender}, ` +
        `fidelity=${evaluation.combinedVisualFidelity.toFixed(1)}, cause=${evaluation.primaryRootCauseBucket})`,
    );
    await workerLoop();
  };

  try {
    const workers = Array.from(
      { length: Math.min(opts.concurrency, selectedSites.length) },
      () => workerLoop(),
    );
    await Promise.all(workers);
  } finally {
    await oracle.stop();
  }

  const results: SiteEvaluation[] = orderedResults.flatMap((r) => (r ? [r] : []));

  const generatedAt = new Date().toISOString();
  const engineSha = readEngineSha(repoRoot);
  const metrics = summarizeCorpus(results);
  const clusters = buildRootCauseClusters(results);

  const evidenceDir = join(repoRoot, "evidence/compat-lab");
  const fullRunSummaryPath = join(opts.outDir, "summary.json");
  const compact = buildCompactEvidence(
    opts.runLabel,
    generatedAt,
    engineSha,
    corpus.version,
    chromeInfo.version,
    results,
  );
  writeFileSync(fullRunSummaryPath, `${JSON.stringify(compact, null, 2)}\n`);

  if (opts.saveEvidencePath) {
    mkdirSync(dirname(opts.saveEvidencePath), { recursive: true });
    writeFileSync(opts.saveEvidencePath, `${JSON.stringify(compact, null, 2)}\n`);
  }
  const endedAt = nowRfc3339Utc();
  const receiptTarget = opts.saveEvidencePath || fullRunSummaryPath;
  const isSubset = opts.priorityOnly || opts.siteFilter !== null;
  writeReceiptForFile(receiptTarget, {
    gate: `compat-lab/${corpus.sites.length}-sites`,
    repoRoot,
    binaryPath: auxBin,
    argv: [process.argv[0] ?? "node", ...process.argv.slice(1)],
    startedAt,
    endedAt,
    corpus: makeCorpus("compat-lab-100", corpus.version, sha256File(opts.corpusPath)),
    selection: makeSelection(
      isSubset ? "subset" : "full",
      isSubset ? opts.runLabel : null,
      corpus.sites.length,
    ),
    counts: countSiteResults(results),
    timeoutMs: opts.timeoutMs,
    processModel: "multi-process-sandboxed",
    reference: {
      name: "chrome-for-testing",
      version: chromeInfo.version,
      sha256: existsSync(chromeInfo.binaryPath) ? sha256File(chromeInfo.binaryPath) : null,
      flags: [],
    },
    gitState,
  });

  const defaultBaseline = join(evidenceDir, "baseline-100-2026-12-15.json");
  const compareTarget = opts.comparePath || (opts.runLabel !== "baseline-100-2026-12-15" ? defaultBaseline : "");
  const baseline = loadBaselineComparison(compareTarget);

  const dashboardPath = generateDashboardHtml(
    opts.outDir,
    evidenceDir,
    opts.runLabel,
    generatedAt,
    chromeInfo.version,
    metrics,
    clusters,
    results,
    baseline,
    null,
    null,
    {
      engineSha,
      reportPath: opts.saveEvidencePath || fullRunSummaryPath,
    },
  );

  console.log(`--- SUMMARY (${opts.runLabel}) ---`);
  if (oracle.restartCount > 0) {
    console.log(`Chrome CDP auto-restarts: ${oracle.restartCount}`);
  }
  console.log(`Meaningful Desktop: ${metrics.meaningfulRendersDesktop}/${metrics.totalSites}`);
  console.log(`Recognizably Correct Desktop: ${metrics.recognizablyCorrectDesktop}/${metrics.totalSites}`);
  console.log(
    `Priority Sites: ${metrics.priorityMeaningfulDesktop}/${metrics.prioritySites} meaningful, ` +
      `${metrics.priorityRecognizableDesktop}/${metrics.prioritySites} recognizably correct`,
  );
  console.log(`Dashboard: ${dashboardPath}`);
  console.log(`Summary JSON: ${fullRunSummaryPath}`);
}

const isMain = process.argv[1] && resolve(process.argv[1]) === resolve(import.meta.filename);
if (isMain) {
  await main();
}
