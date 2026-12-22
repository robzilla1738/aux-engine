// Paired, interleaved browser comparison harness v2 (ROADMAP §9).
//
// Replaces every performance claim previously produced by `tools/perf/replay-bench.ts`.
// Drives both engines through the exact same W3C WebDriver Classic client in
// randomized ABBA launch blocks, computes paired log ratios with two-level
// cluster bootstrap 95% confidence intervals (by page and launch) plus
// tie-corrected Mann-Whitney U, runs A/A host-fitness checks, supports a
// seeded regression negative control, and emits `aux-engine/receipt/2` sidecars
// (without storing `verdict`).
//
// Usage:
//   node tools/perf/compare/cli.ts --mode <aa|compare|negative-control>
//     [--engine-a aux|chrome] [--engine-b chrome|aux]
//     [--plan <plan.json>] [--launches N] [--runs-per-page N]
//     [--metric wallMs|loadMs|firstPaintMs] [--parity-margin F]
//     [--aa-tolerance F] [--bootstrap-resamples N] [--seed N]
//     [--inject-sleep-ms N] [--aux-bin P] [--chrome-bin P]
//     [--chromedriver-bin P] [--headless] [--out <report.json>]

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, platform, release as osRelease, arch, totalmem } from "node:os";
import { dirname, join, resolve } from "node:path";

import {
  asArray,
  asNumber,
  asObject,
  asString,
  parseJsonValue,
} from "../../compat/json-schema.ts";
import {
  makeCorpus,
  makeCounts,
  makeSelection,
  nowRfc3339Utc,
  probeGit,
  sha256File,
  writeReceiptForFile,
  type ReceiptReference,
} from "../../evidence/receipt.ts";
import { defaultFixturePages, startFixtureServer } from "./server.ts";
import {
  evaluateAaCheck,
  generateAbbaSchedule,
  summarizeComparison,
  type ComparisonSummary,
  type MetricDirection,
  type PairedSample,
} from "./stats.ts";
import {
  resolvePinnedChrome,
  resolvePinnedChromedriver,
  startWebDriverServer,
  WebDriverClient,
  type EngineKind,
  type PageMeasurement,
} from "./webdriver.ts";

type CompareMode = "aa" | "compare" | "negative-control";
type MetricKey = "wallMs" | "loadMs" | "firstPaintMs";

interface CliArgs {
  mode: CompareMode;
  engineA: EngineKind;
  engineB: EngineKind;
  planPath: string | null;
  launches: number;
  runsPerPage: number;
  metric: MetricKey;
  direction: MetricDirection;
  parityMargin: number;
  aaTolerance: number;
  bootstrapResamples: number;
  seed: number;
  injectSleepMs: number;
  auxBin: string;
  chromeBin: string;
  chromedriverBin: string;
  headless: boolean;
  timeoutMs: number;
  outPath: string;
}

interface RunPlan {
  name: string;
  pages: string[];
  corpusDigest: string | null;
  launches: number;
  runsPerPage: number;
  metric: MetricKey;
  direction: MetricDirection;
  parityMargin: number;
  aaTolerance: number;
}

function parseMode(raw: string): CompareMode {
  if (raw === "aa" || raw === "compare" || raw === "negative-control") return raw;
  throw new Error(`invalid --mode '${raw}' (expected aa|compare|negative-control)`);
}

function parseEngine(raw: string): EngineKind {
  if (raw === "aux" || raw === "chrome") return raw;
  throw new Error(`invalid engine '${raw}' (expected aux|chrome)`);
}

function parseMetric(raw: string): MetricKey {
  if (raw === "wallMs" || raw === "loadMs" || raw === "firstPaintMs") return raw;
  throw new Error(`invalid --metric '${raw}' (expected wallMs|loadMs|firstPaintMs)`);
}

function parseDirection(raw: string): MetricDirection {
  if (raw === "lower-is-better" || raw === "higher-is-better") return raw;
  throw new Error(`invalid direction '${raw}'`);
}

function parseArgs(repoRoot: string): CliArgs {
  const argv = process.argv.slice(2);
  const flags = new Map<string, string>();
  let headless = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--headless") {
      headless = true;
      continue;
    }
    if (!arg.startsWith("--")) throw new Error(`unexpected argument: ${arg}`);
    const next = argv[i + 1];
    if (next === undefined) throw new Error(`missing value for ${arg}`);
    flags.set(arg, next);
    i++;
  }
  const mode = parseMode(flags.get("--mode") ?? "compare");
  const defaultA: EngineKind = mode === "aa" || mode === "negative-control" ? "chrome" : "aux";
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  return {
    mode,
    engineA: parseEngine(flags.get("--engine-a") ?? defaultA),
    engineB: parseEngine(flags.get("--engine-b") ?? "chrome"),
    planPath: flags.get("--plan") ? resolve(flags.get("--plan") ?? "") : null,
    launches: Number(flags.get("--launches") ?? (mode === "compare" ? "10" : "4")),
    runsPerPage: Number(flags.get("--runs-per-page") ?? (mode === "compare" ? "3" : "1")),
    metric: parseMetric(flags.get("--metric") ?? "wallMs"),
    direction: "lower-is-better",
    parityMargin: Number(flags.get("--parity-margin") ?? "0.05"),
    aaTolerance: Number(flags.get("--aa-tolerance") ?? "0.02"),
    bootstrapResamples: Number(flags.get("--bootstrap-resamples") ?? "2000"),
    seed: Number(flags.get("--seed") ?? String(0x20261222)),
    injectSleepMs: Number(
      flags.get("--inject-sleep-ms") ?? (mode === "negative-control" ? "60" : "0"),
    ),
    auxBin: resolve(flags.get("--aux-bin") ?? join(targetDir, "release", "ae-shell-headless")),
    chromeBin: flags.get("--chrome-bin") ? resolve(flags.get("--chrome-bin") ?? "") : "",
    chromedriverBin: flags.get("--chromedriver-bin")
      ? resolve(flags.get("--chromedriver-bin") ?? "")
      : "",
    headless,
    timeoutMs: Number(flags.get("--timeout-ms") ?? "15000"),
    outPath: resolve(
      flags.get("--out") ?? join(targetDir, `compare-${mode}-report.json`),
    ),
  };
}

function loadPlan(args: CliArgs, fixturePages: string[], fixtureDigest: string): RunPlan {
  if (!args.planPath) {
    return {
      name: `compare-fixture-${args.mode}`,
      pages: fixturePages,
      corpusDigest: fixtureDigest,
      launches: args.launches,
      runsPerPage: args.runsPerPage,
      metric: args.metric,
      direction: args.direction,
      parityMargin: args.parityMargin,
      aaTolerance: args.aaTolerance,
    };
  }
  const raw = asObject(parseJsonValue(readFileSync(args.planPath, "utf8"), "plan"), "plan");
  const pages = asArray(raw.pages, "plan.pages").map((v) => asString(v, "plan.pages[]"));
  return {
    name: asString(raw.name, "plan.name"),
    pages,
    corpusDigest: sha256File(args.planPath),
    launches: asNumber(raw.launches, "plan.launches"),
    runsPerPage: asNumber(raw.runsPerPage, "plan.runsPerPage"),
    metric: parseMetric(asString(raw.metric, "plan.metric")),
    direction: parseDirection(asString(raw.direction, "plan.direction")),
    parityMargin: asNumber(raw.parityMargin, "plan.parityMargin"),
    aaTolerance: asNumber(raw.aaTolerance, "plan.aaTolerance"),
  };
}

function extractMetric(m: PageMeasurement, metric: MetricKey): number | null {
  if (!m.ok) return null;
  if (metric === "wallMs") return m.wallMs;
  if (metric === "loadMs") return m.loadMs;
  return m.firstPaintMs;
}

function formatNum(v: number | null, suffix = ""): string {
  return v === null ? "null" : `${v.toFixed(3)}${suffix}`;
}

function printSummary(
  mode: CompareMode,
  engineA: EngineKind,
  engineB: EngineKind,
  summary: ComparisonSummary,
  aaPass: boolean | null,
): void {
  const est = summary.estimate;
  const mw = summary.mannWhitney;
  const lines = [
    `=== TRUTH-12 compare (${mode}): ${engineA} vs ${engineB} [${summary.metric}] ===`,
    `pairs: ${summary.validPairs}/${summary.totalPairs} valid (${summary.droppedPairs} dropped)`,
    `ratio (A/B): ${est ? `${est.ratio.toFixed(4)} (95% CI [${est.ciLow.toFixed(4)}, ${est.ciHigh.toFixed(4)}], ${est.method})` : "null"}`,
    `mann-whitney: ${mw ? `U=${mw.u.toFixed(1)} z=${mw.z.toFixed(3)} p=${mw.pValue.toExponential(2)}` : "null"}`,
    `p50/p75/p95 A: ${formatNum(summary.p50A, "ms")} / ${formatNum(summary.p75A, "ms")} / ${formatNum(summary.p95A, "ms")}`,
    `p50/p75/p95 B: ${formatNum(summary.p50B, "ms")} / ${formatNum(summary.p75B, "ms")} / ${formatNum(summary.p95B, "ms")}`,
    `claim: ${summary.claim}${aaPass === null ? "" : ` (aa=${aaPass ? "PASS" : "FAIL"})`}`,
  ];
  if (summary.worstPages.length > 0) {
    lines.push("worst pages:");
    for (const p of summary.worstPages) {
      lines.push(
        `  ${p.page}: ratio=${formatNum(p.geoMeanRatio, "x")} A=${formatNum(p.medianA, "ms")} B=${formatNum(p.medianB, "ms")} pairs=${p.pairs}`,
      );
    }
  }
  process.stdout.write(`${lines.join("\n")}\n`);
}

async function runSingleLaunch(
  args: CliArgs,
  plan: RunPlan,
  origin: string,
  chromeBinPath: string,
  chromedriverBinPath: string,
  launch: ReturnType<typeof generateAbbaSchedule>[number],
  bySlotPageRun: Map<string, PageMeasurement>,
): Promise<string[]> {
  const engine: EngineKind = launch.slot === "a" ? args.engineA : args.engineB;
  const serverBin = engine === "aux" ? args.auxBin : chromedriverBinPath;
  if (!existsSync(serverBin)) {
    throw new Error(`binary for ${engine} not found: ${serverBin}`);
  }
  const server = await startWebDriverServer(engine, serverBin, args.timeoutMs);
  const client = new WebDriverClient(server.baseUrl, args.timeoutMs);
  try {
    const sessionFlags = await client.openSession(
      engine,
      engine === "chrome" ? chromeBinPath : undefined,
      args.headless,
    );
    // Single untimed warmup navigation per launch stabilizes connection & font state.
    const warmupUrl = `${origin}${launch.pages[0]}`;
    await client.measurePage(warmupUrl, 0);

    const inject = launch.slot === "a" ? args.injectSleepMs : 0;
    for (const page of launch.pages) {
      const url = page.startsWith("http") ? page : `${origin}${page}`;
      for (let run = 0; run < plan.runsPerPage; run++) {
        // oxlint-disable-next-line eslint/no-await-in-loop -- measurements must run sequentially
        const result = await client.measurePage(url, inject);
        bySlotPageRun.set(`${launch.slot}\0${launch.launch}\0${page}\0${run}`, result);
      }
    }
    return sessionFlags;
  } finally {
    await client.close();
    await server.stop();
  }
}

async function runInterleaved(
  args: CliArgs,
  plan: RunPlan,
  origin: string,
  chromeBinPath: string,
  chromedriverBinPath: string,
): Promise<{
  samples: PairedSample[];
  flagsA: string[];
  flagsB: string[];
  primaryBinaryPath: string;
}> {
  const schedule = generateAbbaSchedule(plan.launches, plan.pages, args.seed);
  const bySlotPageRun = new Map<string, PageMeasurement>();
  const flagsA: string[] = [];
  const flagsB: string[] = [];
  const primaryBinaryPath = args.engineA === "aux" ? args.auxBin : chromeBinPath;

  for (const launch of schedule) {
    // oxlint-disable-next-line eslint/no-await-in-loop -- ABBA launches must not overlap
    const sessionFlags = await runSingleLaunch(
      args,
      plan,
      origin,
      chromeBinPath,
      chromedriverBinPath,
      launch,
      bySlotPageRun,
    );
    if (launch.slot === "a" && flagsA.length === 0) flagsA.push(...sessionFlags);
    if (launch.slot === "b" && flagsB.length === 0) flagsB.push(...sessionFlags);
  }

  // Pair launch blocks sequentially: pair k matches the k-th A launch with the k-th B launch.
  const aLaunches = schedule.filter((s) => s.slot === "a");
  const bLaunches = schedule.filter((s) => s.slot === "b");
  const pairCount = Math.min(aLaunches.length, bLaunches.length);
  const samples: PairedSample[] = [];
  for (let pairIdx = 0; pairIdx < pairCount; pairIdx++) {
    const la = aLaunches[pairIdx];
    const lb = bLaunches[pairIdx];
    const order: "AB" | "BA" = la.launch < lb.launch ? "AB" : "BA";
    for (const page of plan.pages) {
      for (let run = 0; run < plan.runsPerPage; run++) {
        const mA = bySlotPageRun.get(`a\0${la.launch}\0${page}\0${run}`);
        const mB = bySlotPageRun.get(`b\0${lb.launch}\0${page}\0${run}`);
        samples.push({
          page,
          launch: pairIdx,
          run,
          order,
          valueA: mA ? extractMetric(mA, plan.metric) : null,
          valueB: mB ? extractMetric(mB, plan.metric) : null,
          errorA: mA ? mA.error : "missing sample",
          errorB: mB ? mB.error : "missing sample",
        });
      }
    }
  }
  return { samples, flagsA, flagsB, primaryBinaryPath };
}

async function main(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "..", "..", "..");
  const corporaRoot = process.env.AUX_CORPORA_DIR
    ? resolve(process.env.AUX_CORPORA_DIR)
    : process.env.AUX_CORPORA_ROOT
      ? resolve(process.env.AUX_CORPORA_ROOT)
      : join(repoRoot, ".corpora");
  const args = parseArgs(repoRoot);
  const startedAt = nowRfc3339Utc();

  const needsChrome = args.engineA === "chrome" || args.engineB === "chrome";
  const chrome = needsChrome
    ? resolvePinnedChrome(repoRoot, corporaRoot, args.chromeBin || undefined)
    : null;
  const chromedriver = needsChrome
    ? resolvePinnedChromedriver(repoRoot, corporaRoot, args.chromedriverBin || undefined)
    : null;

  const fixture = await startFixtureServer(defaultFixturePages());
  let samples: PairedSample[] = [];
  let flagsA: string[] = [];
  let flagsB: string[] = [];
  let primaryBinaryPath = args.auxBin;
  const plan = loadPlan(args, fixture.pages, fixture.digest);

  try {
    const ran = await runInterleaved(
      args,
      plan,
      fixture.origin,
      chrome?.path ?? "",
      chromedriver?.path ?? "",
    );
    samples = ran.samples;
    flagsA = ran.flagsA;
    flagsB = ran.flagsB;
    primaryBinaryPath = ran.primaryBinaryPath;
  } finally {
    await fixture.close();
  }

  const endedAt = nowRfc3339Utc();
  const summary = summarizeComparison(
    samples,
    plan.metric,
    plan.direction,
    plan.parityMargin,
    args.bootstrapResamples,
    args.seed,
  );
  const aa =
    args.mode === "aa"
      ? evaluateAaCheck(samples, plan.aaTolerance, args.bootstrapResamples, args.seed)
      : null;

  const report = {
    schema: "aux-engine-compare/2",
    mode: args.mode,
    replaces: "tools/perf/replay-bench.ts",
    startedAt,
    endedAt,
    plan,
    engines: {
      a: { kind: args.engineA, flags: flagsA },
      b: { kind: args.engineB, flags: flagsB },
    },
    seed: args.seed,
    injectSleepMs: args.injectSleepMs,
    host: {
      cpu: cpus()[0]?.model ?? null,
      cores: cpus().length,
      ramBytes: totalmem(),
      os: `${platform()} ${osRelease()}`,
      arch: arch(),
      claimEligibility: "provisional-same-machine",
    },
    aa,
    summary,
    samples,
  };

  mkdirSync(dirname(args.outPath), { recursive: true });
  writeFileSync(args.outPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");

  const git = probeGit(repoRoot);
  if (!git.dirty && existsSync(primaryBinaryPath)) {
    const reference: ReceiptReference | null = chrome?.path
      ? {
          name: "chrome-for-testing",
          version: chrome.version ?? null,
          sha256: sha256File(chrome.path),
          flags: flagsB,
        }
      : null;
    const valid = summary.validPairs;
    const failed = summary.droppedPairs;
    const receiptPath = writeReceiptForFile(args.outPath, {
      gate: `perf/compare-${args.mode}`,
      repoRoot,
      binaryPath: primaryBinaryPath,
      argv: process.argv.slice(1),
      startedAt,
      endedAt,
      corpus: makeCorpus(plan.name, null, plan.corpusDigest, null),
      selection: makeSelection("full", null, summary.totalPairs),
      counts: makeCounts({ pass: valid, fail: failed }),
      tolerance: { parityMargin: plan.parityMargin, aaTolerance: plan.aaTolerance },
      timeoutMs: args.timeoutMs,
      processModel: "paired-abba-webdriver",
      reference,
      design: {
        runs: plan.runsPerPage * plan.pages.length * Math.floor(plan.launches / 2),
        launches: plan.launches,
        order: "ABBA-randomized-pages",
        seed: args.seed,
      },
      estimate: summary.estimate
        ? {
            metric: plan.metric,
            value: summary.estimate.ratio,
            ciLow: summary.estimate.ciLow,
            ciHigh: summary.estimate.ciHigh,
            method: summary.estimate.method,
          }
        : null,
      aa: aa ? { ciLow: aa.ciLow, ciHigh: aa.ciHigh } : null,
      gitState: git,
    });
    process.stdout.write(`receipt: ${receiptPath}\n`);
  }

  printSummary(args.mode, args.engineA, args.engineB, summary, aa?.pass ?? null);

  if (args.mode === "aa" && (!aa || !aa.pass)) {
    process.exitCode = 1;
  } else if (args.mode === "negative-control" && summary.claim !== "slower") {
    process.stderr.write(
      `negative-control FAILED: expected claim=slower, got ${summary.claim}\n`,
    );
    process.exitCode = 1;
  }
}

main().catch((err) => {
  process.stderr.write(`compare: ${String(err)}\n`);
  process.exit(2);
});
