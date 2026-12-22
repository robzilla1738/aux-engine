// CLI runner for pinned browser benchmark suites (Speedometer 3.x, JetStream 3.x,
// MotionMark 1.3.x). Emits structured JSON with commit, digest verification,
// Chrome version/flags, A/A band check, and Aux score or exact first error.

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, release, totalmem } from "node:os";
import { dirname, join, resolve } from "node:path";

import { writeReceiptForFile } from "../../evidence/receipt.ts";
import {
  buildSuiteUrl,
  resolveChromeBinary,
  runAuxSuite,
  runChromeSuite,
  type ChromeLocation,
  type SuiteRunResult,
} from "./driver.ts";
import { startStaticServer } from "./server.ts";
import {
  checkAaBand,
  computeSuiteStats,
  computeTreeDigest,
  parseBenchPins,
  type AaCheckResult,
  type BenchPin,
  type SuiteStats,
} from "./stats.ts";

type SuiteChoice = "speedometer" | "jetstream" | "motionmark" | "all";
type RunMode = "aa" | "chrome" | "aux" | "both";

interface CliOptions {
  suite: SuiteChoice;
  mode: RunMode;
  corporaRoot: string;
  runs: number;
  auxBin: string | null;
  timeoutMs: number | null;
  aaTolerance: number;
  query: string;
  outPath: string;
  chromeFlags: string[];
  emitReceipt: boolean;
}

interface VerifiedBench {
  dir: string;
  revision: string;
  digest: string;
}

interface GitHead {
  sha: string;
  dirty: boolean;
}

interface SuiteReport {
  name: BenchPin["name"];
  suite: string;
  url: string;
  revision: string;
  digest: string;
  entry: string;
  selection: {
    kind: "full" | "subset";
    query: string;
  };
  timeoutMs: number;
  ok: boolean;
  chromeStats: SuiteStats | null;
  aa: AaCheckResult | null;
  samplesA: SuiteRunResult[];
  samplesB: SuiteRunResult[];
  chromeRuns: SuiteRunResult[];
  aux: SuiteRunResult | null;
}

function parseSuiteChoice(value: string): SuiteChoice {
  switch (value) {
    case "speedometer":
    case "jetstream":
    case "motionmark":
    case "all":
      return value;
    default:
      throw new Error(`invalid --suite '${value}'`);
  }
}

function parseRunMode(value: string): RunMode {
  switch (value) {
    case "aa":
    case "chrome":
    case "aux":
    case "both":
      return value;
    default:
      throw new Error(`invalid --mode '${value}'`);
  }
}

function parseArgs(argv: string[]): CliOptions {
  const get = (flag: string): string | null => {
    const idx = argv.indexOf(flag);
    return idx >= 0 && idx + 1 < argv.length ? argv[idx + 1] : null;
  };
  const defaultCorpora =
    process.env.AUX_CORPORA_DIR ?? process.env.AUX_CORPORA_ROOT ?? resolve(".corpora");
  const runs = Number(get("--runs") ?? "2");
  if (!Number.isInteger(runs) || runs < 1) {
    throw new Error(`invalid --runs '${String(runs)}'`);
  }
  const mode = parseRunMode(get("--mode") ?? "aa");
  if (mode === "aa" && runs < 2) {
    throw new Error("--mode aa requires --runs >= 2 to estimate a 95% confidence interval");
  }
  const timeoutRaw = get("--timeout-ms");
  const timeoutMs = timeoutRaw ? Number(timeoutRaw) : null;
  if (timeoutMs !== null && (!Number.isInteger(timeoutMs) || timeoutMs < 1_000)) {
    throw new Error(`invalid --timeout-ms '${String(timeoutRaw)}'`);
  }
  const aaTolerance = Number(get("--aa-tolerance") ?? "0.02");
  const outPath = get("--out");
  if (!outPath) {
    throw new Error("required: --out <receipt.json>");
  }
  const chromeFlagsRaw = get("--chrome-flag");
  return {
    suite: parseSuiteChoice(get("--suite") ?? "all"),
    mode,
    corporaRoot: resolve(get("--corpora-root") ?? defaultCorpora),
    runs,
    auxBin: get("--aux-bin") ? resolve(get("--aux-bin") ?? "") : null,
    timeoutMs,
    aaTolerance,
    query: get("--query") ?? "",
    outPath: resolve(outPath),
    chromeFlags: chromeFlagsRaw ? chromeFlagsRaw.split(",").filter(Boolean) : [],
    emitReceipt: argv.includes("--emit-receipt"),
  };
}

function defaultTimeoutFor(suite: BenchPin["name"]): number {
  return suite === "speedometer" ? 300_000 : 600_000;
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function verifyBenchCheckout(pin: BenchPin, corporaRoot: string): VerifiedBench {
  const dir = join(corporaRoot, "benches", pin.name);
  if (!existsSync(join(dir, ".git"))) {
    throw new Error(`bench '${pin.name}' not provisioned at ${dir}; run provision-corpora.ts --benches-only`);
  }
  const revision = execFileSync("git", ["-C", dir, "rev-parse", "HEAD"], { encoding: "utf8" }).trim();
  if (revision !== pin.revision) {
    throw new Error(`bench '${pin.name}' HEAD ${revision} != pinned ${pin.revision}`);
  }
  const status = execFileSync("git", ["-C", dir, "status", "--porcelain=v1"], { encoding: "utf8" }).trim();
  if (status.length > 0) {
    throw new Error(`bench '${pin.name}' checkout is dirty`);
  }
  const digest = computeTreeDigest(dir);
  if (digest !== pin.digest) {
    throw new Error(`bench '${pin.name}' tree digest ${digest} != pinned ${pin.digest}`);
  }
  return { dir, revision, digest };
}

function gitHead(repoRoot: string): GitHead {
  try {
    const sha = execFileSync("git", ["-C", repoRoot, "rev-parse", "HEAD"], { encoding: "utf8" }).trim();
    const dirty = execFileSync("git", ["-C", repoRoot, "status", "--porcelain=v1"], { encoding: "utf8" }).trim().length > 0;
    return { sha, dirty };
  } catch {
    return { sha: "", dirty: true };
  }
}

async function runAaPairs(
  chromeBinary: string,
  pin: BenchPin,
  url: string,
  timeoutMs: number,
  chromeFlags: string[],
  remaining: number,
  samplesA: SuiteRunResult[],
  samplesB: SuiteRunResult[],
): Promise<boolean> {
  if (remaining <= 0) return true;
  const runA = await runChromeSuite(chromeBinary, pin, url, timeoutMs, chromeFlags);
  const runB = await runChromeSuite(chromeBinary, pin, url, timeoutMs, chromeFlags);
  samplesA.push(runA);
  samplesB.push(runB);
  const restOk = await runAaPairs(chromeBinary, pin, url, timeoutMs, chromeFlags, remaining - 1, samplesA, samplesB);
  return runA.ok && runB.ok && restOk;
}

async function runChromeSequential(
  chromeBinary: string,
  pin: BenchPin,
  url: string,
  timeoutMs: number,
  chromeFlags: string[],
  remaining: number,
  out: SuiteRunResult[],
): Promise<boolean> {
  if (remaining <= 0) return true;
  const res = await runChromeSuite(chromeBinary, pin, url, timeoutMs, chromeFlags);
  out.push(res);
  const restOk = await runChromeSequential(chromeBinary, pin, url, timeoutMs, chromeFlags, remaining - 1, out);
  return res.ok && restOk;
}

async function runSuite(
  pin: BenchPin,
  opts: CliOptions,
  chrome: ChromeLocation | null,
): Promise<SuiteReport> {
  const verified = verifyBenchCheckout(pin, opts.corporaRoot);
  const server = await startStaticServer(verified.dir);
  const url = buildSuiteUrl(server.baseUrl, pin, opts.query);
  const timeoutMs = opts.timeoutMs ?? defaultTimeoutFor(pin.name);
  const samplesA: SuiteRunResult[] = [];
  const samplesB: SuiteRunResult[] = [];
  const chromeRuns: SuiteRunResult[] = [];
  let auxResult: SuiteRunResult | null = null;
  let aa: AaCheckResult | null = null;
  let ok = true;

  try {
    if (opts.mode === "aa") {
      if (!chrome) throw new Error("pinned Chrome binary not found");
      ok = await runAaPairs(chrome.binaryPath, pin, url, timeoutMs, opts.chromeFlags, opts.runs, samplesA, samplesB);
      if (ok) {
        aa = checkAaBand(
          samplesA.flatMap((r) => (r.score === null ? [] : [r.score])),
          samplesB.flatMap((r) => (r.score === null ? [] : [r.score])),
          opts.aaTolerance,
        );
        if (!aa.pass) ok = false;
      }
    } else if (opts.mode === "chrome" || opts.mode === "both") {
      if (!chrome) throw new Error("pinned Chrome binary not found");
      ok = await runChromeSequential(chrome.binaryPath, pin, url, timeoutMs, opts.chromeFlags, opts.runs, chromeRuns);
    }
    if (opts.mode === "aux" || opts.mode === "both") {
      if (!opts.auxBin || !existsSync(opts.auxBin)) {
        throw new Error(`--aux-bin missing or not found: ${String(opts.auxBin)}`);
      }
      auxResult = await runAuxSuite(opts.auxBin, pin, url, timeoutMs);
      if (!auxResult.ok) ok = false;
    }
  } finally {
    await server.close();
  }

  const allChromeScores = [...samplesA, ...samplesB, ...chromeRuns].flatMap((r) =>
    r.ok && r.score !== null ? [r.score] : [],
  );

  return {
    name: pin.name,
    suite: pin.suite,
    url: pin.url,
    revision: verified.revision,
    digest: verified.digest,
    entry: pin.entry,
    selection: {
      kind: opts.query.length === 0 ? "full" : "subset",
      query: opts.query,
    },
    timeoutMs,
    ok,
    chromeStats: allChromeScores.length > 0 ? computeSuiteStats(allChromeScores) : null,
    aa,
    samplesA,
    samplesB,
    chromeRuns,
    aux: auxResult,
  };
}

async function runSuitesSequential(
  pins: BenchPin[],
  index: number,
  opts: CliOptions,
  chrome: ChromeLocation | null,
  acc: SuiteReport[],
): Promise<void> {
  if (index >= pins.length) return;
  acc.push(await runSuite(pins[index], opts, chrome));
  await runSuitesSequential(pins, index + 1, opts, chrome, acc);
}

async function main(): Promise<void> {
  const opts = parseArgs(process.argv.slice(2));
  const repoRoot = resolve(".");
  const allPins = parseBenchPins(readFileSync(join(repoRoot, "corpus-pins.toml"), "utf8"));
  const selected = opts.suite === "all" ? allPins : allPins.filter((pin) => pin.name === opts.suite);
  if (selected.length === 0) {
    throw new Error(`suite '${opts.suite}' not found in corpus-pins.toml`);
  }
  const needsChrome = opts.mode === "aa" || opts.mode === "chrome" || opts.mode === "both";
  const chrome = needsChrome ? resolveChromeBinary(repoRoot) : null;
  if (needsChrome && !chrome) {
    throw new Error("no Chrome binary found (expected pinned chrome-for-testing)");
  }

  const startedAt = new Date().toISOString();
  const suites: SuiteReport[] = [];
  await runSuitesSequential(selected, 0, opts, chrome, suites);
  const endedAt = new Date().toISOString();
  const git = gitHead(repoRoot);
  const report = {
    schema: "aux-engine/browser-bench@1",
    mode: opts.mode,
    startedAt,
    endedAt,
    engineSha: git.sha,
    dirty: git.dirty,
    host: {
      cpu: cpus()[0]?.model ?? "unknown",
      cores: cpus().length,
      ramBytes: totalmem(),
      platform: `${process.platform}/${process.arch}`,
      kernel: release(),
    },
    reference: chrome
      ? {
          name: "chrome-for-testing",
          version: chrome.version,
          source: chrome.source,
          sha256: sha256File(chrome.binaryPath),
        }
      : null,
    auxBinarySha256: opts.auxBin && existsSync(opts.auxBin) ? sha256File(opts.auxBin) : null,
    suites,
    ok: suites.every((s) => s.ok),
  };

  mkdirSync(dirname(opts.outPath), { recursive: true });
  writeFileSync(opts.outPath, `${JSON.stringify(report, null, 2)}\n`);
  if (opts.emitReceipt) {
    const binaryPath = opts.auxBin ?? chrome?.binaryPath;
    if (!binaryPath || !existsSync(binaryPath)) {
      throw new Error("--emit-receipt requires an existing --aux-bin or Chrome binary");
    }
    const passCount = suites.filter((s) => s.ok).length;
    const failCount = suites.length - passCount;
    const first = suites[0];
    const receiptPath = writeReceiptForFile(opts.outPath, {
      gate: `browser-bench-${opts.suite}-${opts.mode}`,
      repoRoot,
      binaryPath,
      argv: process.argv.slice(2),
      startedAt,
      endedAt,
      corpus: {
        name: opts.suite === "all" ? "browser-bench-all" : first.name,
        revision: opts.suite === "all" ? null : first.revision,
        digest: opts.suite === "all" ? null : first.digest,
        patchDigest: null,
      },
      selection: {
        kind: opts.query.length === 0 ? "full" : "subset",
        expression: opts.query.length === 0 ? opts.suite : `${opts.suite}?${opts.query}`,
        inventoryCount: selected.length,
      },
      counts: {
        total: suites.length,
        executed: suites.length,
        pass: passCount,
        fail: failCount,
        error: 0,
        timeout: 0,
        crash: 0,
        skip: 0,
        unrun: 0,
        manual: 0,
      },
      processModel: opts.mode === "aa" || opts.mode === "chrome" ? "multi-process-chrome" : "ae-shell-headless",
      tolerance: { aaHalfWidth: opts.aaTolerance },
      timeoutMs: opts.timeoutMs ?? (opts.suite === "speedometer" ? 300_000 : 600_000),
      reference: chrome
        ? {
            name: "chrome-for-testing",
            version: chrome.version,
            sha256: sha256File(chrome.binaryPath),
            flags: opts.chromeFlags,
          }
        : null,
      design: {
        runs: opts.runs,
        launches: opts.mode === "aa" ? opts.runs * 2 : opts.runs,
        order: opts.mode === "aa" ? "AA" : "sequential",
        seed: null,
      },
      estimate: first.chromeStats
        ? {
            metric: first.name === "speedometer" ? "runs-per-min" : "score",
            value: first.chromeStats.median,
            ciLow: first.aa ? first.aa.ciLow : null,
            ciHigh: first.aa ? first.aa.ciHigh : null,
            method: "paired-log-ratio-t95",
          }
        : null,
      aa: first.aa ? { ciLow: first.aa.ciLow, ciHigh: first.aa.ciHigh } : null,
    });
    console.log(`browser-bench receipt: ${receiptPath}`);
  }
  for (const s of suites) {
    console.log(
      `browser-bench[${s.name}]: ok=${String(s.ok)} chromeMedian=${s.chromeStats ? s.chromeStats.median.toFixed(2) : "null"}`
        + (s.aa ? ` aa=[${s.aa.ciLow.toFixed(4)},${s.aa.ciHigh.toFixed(4)}]:${s.aa.pass ? "PASS" : "FAIL"}` : "")
        + (s.aux ? ` aux=${s.aux.ok ? String(s.aux.score) : `ERR(${s.aux.firstError ?? "unknown"})`}` : ""),
    );
  }
  if (!report.ok) {
    process.exitCode = 1;
  }
}

await main();
