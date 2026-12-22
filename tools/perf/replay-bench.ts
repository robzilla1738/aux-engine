// Deterministic 300-page replay benchmark: Aux Engine release path vs Chrome on
// the same machine. The local replay server serves recorded network responses;
// Chrome is driven over CDP and its paint/LCP/navigation timings are read from
// the page's own Performance entries. If Chrome is unavailable the report says
// so and the process exits nonzero; no comparison numbers are fabricated.
//
// Usage:
//   node tools/perf/replay-bench.ts [--corpus <300-pages.tsv>]
//        [--out <report.json>] [--trace-dir <dir>]
//        [--aux-bin <replay_bench>] [--chrome-bin <chrome>] [--timeout-ms N]

import { execFileSync, spawn, spawnSync, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, platform, release as osRelease, arch } from "node:os";
import { dirname, join, resolve } from "node:path";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
  type JsonObject,
} from "../compat/json-schema.ts";
import {
  makeCorpus,
  makeCounts,
  makeSelection,
  nowRfc3339Utc,
  probeGit,
  sha256File,
  writeReceiptForFile,
} from "../evidence/receipt.ts";
import { ReplayChrome, resolveChromeBinary } from "./replay-chrome.ts";

interface CliOptions {
  corpus: string;
  out: string;
  traceDir: string;
  auxBin: string;
  chromeBin: string;
  timeoutMs: number;
}

interface PageTiming {
  url: string;
  ok: boolean;
  error: string;
  firstPaintMs: number | null;
  lcpMs: number | null;
  loadMs: number | null;
  wallMs: number | null;
  lcpAreaPx2: number | null;
}

interface MetricSummary {
  count: number;
  median: number | null;
  mean: number | null;
  p95: number | null;
}

interface ProcessTimeMetrics {
  userMs: number;
  sysMs: number;
  totalCpuMs: number;
  peakRssMb: number;
}

interface CorpusPages {
  pages: string[];
  responses: number;
}

interface AuxRunResult {
  report: EngineReport;
  rawReportPath: string;
  command: string;
  timeMetrics: ProcessTimeMetrics | null;
}

interface ChromeRunResult {
  report: EngineReport;
  command: string;
  wallMs: number;
  samplerSamples: number;
}

interface EngineReport {
  measured: boolean;
  reason: string;
  binary: string;
  pagesTotal: number;
  pagesSucceeded: number;
  pagesFailed: number;
  sum: {
    firstPaintMs: MetricSummary;
    lcpMs: MetricSummary;
    loadMs: MetricSummary;
    wallMs: MetricSummary;
  };
  totalCpuMs: number | null;
  peakRssMb: number | null;
  cpuMeasurement: string;
  memoryMeasurement: string;
  pages: PageTiming[];
}

function parseArgs(repoRoot: string): CliOptions {
  const args = process.argv.slice(2);
  const values = new Map<string, string>();
  for (let index = 0; index < args.length; index++) {
    const arg = args[index];
    if (arg.startsWith("--")) {
      const next = args[index + 1];
      if (next === undefined) throw new Error(`missing value for ${arg}`);
      values.set(arg, next);
      index++;
    } else {
      throw new Error(`unexpected argument ${arg}`);
    }
  }
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  return {
    corpus: resolve(
      values.get("--corpus") ?? join(repoRoot, "tools/perf/replay-corpus/300-pages.tsv"),
    ),
    out: resolve(values.get("--out") ?? join(targetDir, "replay-corpus-300-report.json")),
    traceDir: values.get("--trace-dir")
      ? resolve(values.get("--trace-dir") ?? "")
      : "",
    auxBin: resolve(values.get("--aux-bin") ?? join(targetDir, "release", "replay_bench")),
    chromeBin: values.get("--chrome-bin") ? resolve(values.get("--chrome-bin") ?? "") : "",
    timeoutMs: Number(values.get("--timeout-ms") ?? "30000"),
  };
}

function loadCorpusPages(path: string): CorpusPages {
  const text = readFileSync(path, "utf8");
  const lines = text.split(/\r?\n/);
  if ((lines[0] ?? "").trim() !== "aux-engine-replay-corpus/1") {
    throw new Error(`unsupported replay corpus header in ${path}`);
  }
  const pages: string[] = [];
  let responses = 0;
  for (let index = 1; index < lines.length; index++) {
    const line = lines[index].trim();
    if (!line || line.startsWith("#")) continue;
    const fields = line.split(" ");
    if (fields[0] === "PAGE" && fields.length === 2) {
      pages.push(fields[1]);
    } else if (fields[0] === "RESPONSE" && fields.length >= 2) {
      responses++;
    } else {
      throw new Error(`malformed corpus line ${index + 1}`);
    }
  }
  if (pages.length === 0) throw new Error("replay corpus has no pages");
  return { pages, responses };
}

function numberOrNull(obj: JsonObject, key: string): number | null {
  const value = obj[key];
  if (value === undefined || value === null) return null;
  return asNumber(value, key);
}

function nsToMs(value: number | null): number | null {
  if (value === null) return null;
  return value / 1_000_000;
}

function round3(value: number | null): number | null {
  if (value === null) return null;
  return Math.round(value * 1000) / 1000;
}

function summarize(values: Array<number | null>): MetricSummary {
  const numbers: number[] = [];
  for (const value of values) {
    if (value !== null && Number.isFinite(value)) numbers.push(value);
  }
  numbers.sort((a, b) => a - b);
  if (numbers.length === 0) {
    return { count: 0, median: null, mean: null, p95: null };
  }
  const mid = Math.floor(numbers.length / 2);
  const median =
    numbers.length % 2 === 1 ? numbers[mid] : (numbers[mid - 1] + numbers[mid]) / 2;
  const sum = numbers.reduce((total, value) => total + value, 0);
  const p95Index = Math.min(numbers.length - 1, Math.ceil(numbers.length * 0.95) - 1);
  return {
    count: numbers.length,
    median: round3(median),
    mean: round3(sum / numbers.length),
    p95: round3(numbers[p95Index]),
  };
}

function parseTimeOutput(stderr: string): ProcessTimeMetrics | null {
  const mac = /([\d.]+)\s+real\s+([\d.]+)\s+user\s+([\d.]+)\s+sys/.exec(stderr);
  const macRss = /(\d+)\s+maximum resident set size/.exec(stderr);
  if (mac && macRss) {
    const userMs = Number(mac[2]) * 1000;
    const sysMs = Number(mac[3]) * 1000;
    return {
      userMs,
      sysMs,
      totalCpuMs: userMs + sysMs,
      peakRssMb: Number(macRss[1]) / (1024 * 1024),
    };
  }
  const linuxUser = /User time \(seconds\):\s*([\d.]+)/.exec(stderr);
  const linuxSys = /System time \(seconds\):\s*([\d.]+)/.exec(stderr);
  const linuxRss = /Maximum resident set size \(kbytes\):\s*(\d+)/.exec(stderr);
  if (linuxUser && linuxSys && linuxRss) {
    const userMs = Number(linuxUser[1]) * 1000;
    const sysMs = Number(linuxSys[1]) * 1000;
    return {
      userMs,
      sysMs,
      totalCpuMs: userMs + sysMs,
      peakRssMb: Number(linuxRss[1]) / 1024,
    };
  }
  return null;
}

function parsePsTimeMs(raw: string): number {
  const parts = raw.split(":").map((part) => Number(part));
  if (parts.some((part) => !Number.isFinite(part))) return 0;
  let seconds = 0;
  for (const part of parts) seconds = seconds * 60 + part;
  return seconds * 1000;
}

class ChromeTreeSampler {
  private readonly profileDir: string;
  private readonly cpuByPid = new Map<number, number>();
  private peakRssKb = 0;
  private samples = 0;
  private failures = 0;

  constructor(profileDir: string) {
    this.profileDir = profileDir;
  }

  sample(): void {
    let output = "";
    try {
      output = execFileSync("ps", ["-ww", "-axo", "pid=,ppid=,rss=,time=,command="], {
        encoding: "utf8",
        timeout: 5_000,
        stdio: ["ignore", "pipe", "ignore"],
      });
    } catch {
      this.failures++;
      return;
    }
    interface Row {
      pid: number;
      ppid: number;
      rssKb: number;
      cpuMs: number;
      command: string;
    }
    const rows: Row[] = [];
    for (const line of output.split("\n")) {
      const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/.exec(line);
      if (!match) continue;
      rows.push({
        pid: Number(match[1]),
        ppid: Number(match[2]),
        rssKb: Number(match[3]),
        cpuMs: parsePsTimeMs(match[4]),
        command: match[5],
      });
    }
    const children = new Map<number, number[]>();
    const byPid = new Map<number, Row>();
    for (const row of rows) {
      byPid.set(row.pid, row);
      const list = children.get(row.ppid) ?? [];
      list.push(row.pid);
      children.set(row.ppid, list);
    }
    const roots = rows
      .filter((row) => row.command.includes(this.profileDir))
      .map((row) => row.pid);
    const tree = new Set<number>();
    const queue = [...roots];
    while (queue.length > 0) {
      const pid = queue.pop();
      if (pid === undefined || tree.has(pid)) continue;
      tree.add(pid);
      for (const child of children.get(pid) ?? []) queue.push(child);
    }
    let rssKb = 0;
    for (const pid of tree) {
      const row = byPid.get(pid);
      if (!row) continue;
      rssKb += row.rssKb;
      const previous = this.cpuByPid.get(pid) ?? 0;
      if (row.cpuMs > previous) this.cpuByPid.set(pid, row.cpuMs);
    }
    if (rssKb > this.peakRssKb) this.peakRssKb = rssKb;
    this.samples++;
  }

  totalCpuMs(): number | null {
    if (this.samples === 0 || this.failures === this.samples) return null;
    let total = 0;
    for (const cpuMs of this.cpuByPid.values()) total += cpuMs;
    return total;
  }

  peakRssMb(): number | null {
    if (this.samples === 0 || this.failures === this.samples) return null;
    return this.peakRssKb / 1024;
  }

  sampleCount(): number {
    return this.samples;
  }
}

class ReplayServerHandle {
  readonly baseUrl: string;
  private readonly child: ChildProcessWithoutNullStreams;

  private constructor(child: ChildProcessWithoutNullStreams, baseUrl: string) {
    this.child = child;
    this.baseUrl = baseUrl;
  }

  static async start(auxBin: string, corpus: string): Promise<ReplayServerHandle> {
    const child = spawn(auxBin, ["--corpus", corpus, "--serve"], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stderr.on("data", (chunk: Buffer) => {
      stderr += chunk.toString("utf8");
    });
    const baseUrl = await new Promise<string>((resolveUrl, rejectUrl) => {
      const timer = setTimeout(() => rejectUrl(new Error(`replay server did not start: ${stderr}`)), 15_000);
      child.stdout.on("data", (chunk: Buffer) => {
        stdout += chunk.toString("utf8");
        const newline = stdout.indexOf("\n");
        if (newline >= 0) {
          clearTimeout(timer);
          resolveUrl(stdout.slice(0, newline).trim());
        }
      });
      child.once("exit", (code) => {
        clearTimeout(timer);
        rejectUrl(new Error(`replay server exited early (${String(code)}): ${stderr}`));
      });
    });
    return new ReplayServerHandle(child, baseUrl);
  }

  async stop(): Promise<void> {
    try {
      this.child.stdin.end();
    } catch {
      // Stdin may already be closed.
    }
    await new Promise<void>((done) => {
      let finished = false;
      const finish = (): void => {
        if (finished) return;
        finished = true;
        done();
      };
      this.child.once("exit", finish);
      setTimeout(() => {
        this.child.kill("SIGKILL");
        finish();
      }, 2_000);
    });
  }
}

function runAux(
  options: CliOptions,
  baseUrl: string,
  targetDir: string,
): AuxRunResult {
  const rawReportPath = join(targetDir, "replay", "aux-report.json");
  mkdirSync(dirname(rawReportPath), { recursive: true });
  const auxArgs = [
    "--corpus",
    options.corpus,
    "--base-url",
    baseUrl,
    "--out",
    rawReportPath,
  ];
  if (options.traceDir) auxArgs.push("--trace-dir", options.traceDir);
  const timeBin = existsSync("/usr/bin/time") ? "/usr/bin/time" : "";
  const timeArgs = platform() === "darwin" ? ["-l"] : ["-v"];
  const command = timeBin
    ? `${timeBin} ${timeArgs.join(" ")} ${options.auxBin} ${auxArgs.join(" ")}`
    : `${options.auxBin} ${auxArgs.join(" ")}`;
  const result = timeBin
    ? spawnSync(timeBin, [...timeArgs, options.auxBin, ...auxArgs], {
        encoding: "utf8",
        maxBuffer: 64 * 1024 * 1024,
        timeout: 15 * 60_000,
      })
    : spawnSync(options.auxBin, auxArgs, {
        encoding: "utf8",
        maxBuffer: 64 * 1024 * 1024,
        timeout: 15 * 60_000,
      });
  const stderr = String(result.stderr ?? "");
  const timeMetrics = timeBin ? parseTimeOutput(stderr) : null;
  if (!existsSync(rawReportPath)) {
    throw new Error(
      `Aux replay runner produced no report (status ${String(result.status)}): ${stderr.slice(0, 500)}`,
    );
  }
  const parsed = asObject(
    parseJsonValue(readFileSync(rawReportPath, "utf8"), "aux-report"),
    "aux-report",
  );
  const pages: PageTiming[] = asArray(
    parsed.pages ?? [],
    "aux-report.pages",
  ).map((entry) => {
    const page = asObject(entry, "aux.page");
    return {
      url: asString(page.url ?? "", "url"),
      ok: asBoolean(page.ok ?? false, "ok"),
      error: optionalString(page, "error", ""),
      firstPaintMs: nsToMs(numberOrNull(page, "first_paint_ns")),
      lcpMs: nsToMs(numberOrNull(page, "lcp_ns")),
      loadMs: nsToMs(numberOrNull(page, "load_ns")),
      wallMs: nsToMs(numberOrNull(page, "wall_ns")),
      lcpAreaPx2: numberOrNull(page, "lcp_area_px2"),
    };
  });
  const pagesTotal = Number(parsed.pages_total ?? pages.length);
  const pagesSucceeded = pages.filter((page) => page.ok).length;
  const report: EngineReport = {
    measured: true,
    reason: "",
    binary: options.auxBin,
    pagesTotal,
    pagesSucceeded,
    pagesFailed: pagesTotal - pagesSucceeded,
    sum: {
      firstPaintMs: summarize(pages.map((page) => page.firstPaintMs)),
      lcpMs: summarize(pages.map((page) => page.lcpMs)),
      loadMs: summarize(pages.map((page) => page.loadMs)),
      wallMs: summarize(pages.map((page) => page.wallMs)),
    },
    totalCpuMs: timeMetrics ? round3(timeMetrics.totalCpuMs) : null,
    peakRssMb: timeMetrics ? round3(timeMetrics.peakRssMb) : null,
    cpuMeasurement: timeMetrics
      ? "/usr/bin/time process rusage (user+sys, includes waited children)"
      : "unmeasured (/usr/bin/time unavailable)",
    memoryMeasurement: timeMetrics
      ? "/usr/bin/time maximum resident set size"
      : "unmeasured (/usr/bin/time unavailable)",
    pages,
  };
  return { report, rawReportPath, command, timeMetrics };
}

function unmeasuredChrome(reason: string, binary: string, pagesTotal: number): EngineReport {
  return {
    measured: false,
    reason,
    binary,
    pagesTotal,
    pagesSucceeded: 0,
    pagesFailed: pagesTotal,
    sum: {
      firstPaintMs: summarize([]),
      lcpMs: summarize([]),
      loadMs: summarize([]),
      wallMs: summarize([]),
    },
    totalCpuMs: null,
    peakRssMb: null,
    cpuMeasurement: "unmeasured (Chrome unavailable)",
    memoryMeasurement: "unmeasured (Chrome unavailable)",
    pages: [],
  };
}

async function runChrome(
  options: CliOptions,
  repoRoot: string,
  pages: string[],
  baseUrl: string,
  targetDir: string,
): Promise<ChromeRunResult> {
  const location = options.chromeBin
    ? { binaryPath: options.chromeBin, version: "explicit --chrome-bin", source: "--chrome-bin" }
    : resolveChromeBinary(repoRoot);
  if (!location) {
    return {
      report: unmeasuredChrome(
        "Chrome binary not found (checked AE_CHROME_BIN, pinned Chrome for Testing, system Chrome)",
        "",
        pages.length,
      ),
      command: "",
      wallMs: 0,
      samplerSamples: 0,
    };
  }
  const profileDir = join(targetDir, "replay", ".chrome-profile");
  mkdirSync(dirname(profileDir), { recursive: true });
  const chrome = new ReplayChrome(location.binaryPath, profileDir);
  const started = Date.now();
  try {
    await chrome.start();
  } catch (error) {
    return {
      report: unmeasuredChrome(
        error instanceof Error ? error.message : "Chrome failed to start",
        location.binaryPath,
        pages.length,
      ),
      command: `${location.binaryPath} --headless=new ...`,
      wallMs: Date.now() - started,
      samplerSamples: 0,
    };
  }
  const sampler = new ChromeTreeSampler(profileDir);
  sampler.sample();
  const timer = setInterval(() => sampler.sample(), 20);
  const results: PageTiming[] = [];
  for (const pagePath of pages) {
    const url = `${baseUrl.replace(/\/$/, "")}${pagePath}`;
    const pageStarted = Date.now();
    // One persistent tab navigates the corpus sequentially; parallel tabs would
    // change Chrome's process/CPU and paint timing semantics.
    // oxlint-disable-next-line eslint/no-await-in-loop
    const timing = await chrome.measure(url, options.timeoutMs);
    const wallMs = Date.now() - pageStarted;
    results.push({
      url,
      ok: timing.ok,
      error: timing.error,
      firstPaintMs: timing.firstPaintMs,
      lcpMs: timing.lcpMs,
      loadMs: timing.loadMs,
      wallMs,
      lcpAreaPx2: timing.lcpSizePx2,
    });
    sampler.sample();
  }
  sampler.sample();
  clearInterval(timer);
  const wallMs = Date.now() - started;
  const totalCpuMs = sampler.totalCpuMs();
  const peakRssMb = sampler.peakRssMb();
  await chrome.stop();
  const succeeded = results.filter((page) => page.ok).length;
  const report: EngineReport = {
    measured: true,
    reason: "",
    binary: location.binaryPath,
    pagesTotal: pages.length,
    pagesSucceeded: succeeded,
    pagesFailed: pages.length - succeeded,
    sum: {
      firstPaintMs: summarize(results.map((page) => page.firstPaintMs)),
      lcpMs: summarize(results.map((page) => page.lcpMs)),
      loadMs: summarize(results.map((page) => page.loadMs)),
      wallMs: summarize(results.map((page) => page.wallMs)),
    },
    totalCpuMs: totalCpuMs === null ? null : round3(totalCpuMs),
    peakRssMb: peakRssMb === null ? null : round3(peakRssMb),
    cpuMeasurement: "ps process-tree cumulative user+sys CPU TIME (20 ms sampling)",
    memoryMeasurement: "ps process-tree RSS sum peak (20 ms sampling)",
    pages: results,
  };
  return {
    report,
    command: `${location.binaryPath} --headless=new --remote-debugging-port=0`,
    wallMs,
    samplerSamples: sampler.sampleCount(),
  };
}

function summaryToJson(summary: MetricSummary): JsonObject {
  return {
    count: summary.count,
    median_ms: summary.median,
    mean_ms: summary.mean,
    p95_ms: summary.p95,
  };
}

function engineToJson(report: EngineReport): JsonObject {
  return {
    measured: report.measured,
    reason: report.reason,
    binary: report.binary,
    pages_total: report.pagesTotal,
    pages_succeeded: report.pagesSucceeded,
    pages_failed: report.pagesFailed,
    metrics: {
      first_paint: summaryToJson(report.sum.firstPaintMs),
      lcp: summaryToJson(report.sum.lcpMs),
      load: summaryToJson(report.sum.loadMs),
      wall: summaryToJson(report.sum.wallMs),
    },
    total_cpu_ms: report.totalCpuMs,
    peak_rss_mb: report.peakRssMb,
    cpu_measurement: report.cpuMeasurement,
    memory_measurement: report.memoryMeasurement,
    pages: report.pages.map((page) => ({
      url: page.url,
      ok: page.ok,
      error: page.error,
      first_paint_ms: round3(page.firstPaintMs),
      lcp_ms: round3(page.lcpMs),
      load_ms: round3(page.loadMs),
      wall_ms: round3(page.wallMs),
      lcp_area_px2: page.lcpAreaPx2,
    })),
  };
}

function ratio(aux: number | null, chrome: number | null): number | null {
  if (aux === null || chrome === null || chrome <= 0) return null;
  return Math.round((aux / chrome) * 1000) / 1000;
}

function compare(aux: EngineReport, chrome: EngineReport): JsonObject | null {
  if (!aux.measured || !chrome.measured) return null;
  return {
    first_paint_median_ratio: ratio(aux.sum.firstPaintMs.median, chrome.sum.firstPaintMs.median),
    lcp_median_ratio: ratio(aux.sum.lcpMs.median, chrome.sum.lcpMs.median),
    load_median_ratio: ratio(aux.sum.loadMs.median, chrome.sum.loadMs.median),
    total_cpu_ratio: ratio(aux.totalCpuMs, chrome.totalCpuMs),
    peak_rss_ratio: ratio(aux.peakRssMb, chrome.peakRssMb),
  };
}

function gitCommit(repoRoot: string): string {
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

async function main(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const options = parseArgs(repoRoot);
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  if (!existsSync(options.auxBin)) {
    throw new Error(
      `Aux replay runner not found at ${options.auxBin}; build with cargo build --release -p ae-testing --bin replay_bench`,
    );
  }
  if (!existsSync(options.corpus)) {
    throw new Error(`Corpus not found: ${options.corpus}`);
  }
  const corpusBytes = readFileSync(options.corpus);
  const corpusDigest = createHash("sha256").update(corpusBytes).digest("hex");
  const { pages, responses } = loadCorpusPages(options.corpus);

  const server = await ReplayServerHandle.start(options.auxBin, options.corpus);
  const gitState = probeGit(repoRoot);
  const startedAt = nowRfc3339Utc();
  let auxRun: AuxRunResult;
  let chromeRun: ChromeRunResult;
  try {
    auxRun = runAux(options, server.baseUrl, targetDir);
    chromeRun = await runChrome(options, repoRoot, pages, server.baseUrl, targetDir);
  } finally {
    await server.stop();
  }

  const comparison = compare(auxRun.report, chromeRun.report);
  const cpuInfo = cpus()[0];
  const report: JsonObject = {
    schema: "aux-engine/replay-comparison/1",
    generated_at: new Date().toISOString(),
    commit: gitCommit(repoRoot),
    host: {
      platform: platform(),
      release: osRelease(),
      arch: arch(),
      cpu_model: cpuInfo ? cpuInfo.model : "",
      cpu_count: cpus().length,
      node: process.version,
    },
    viewport: { width: 1280, height: 800 },
    corpus: {
      path: options.corpus,
      sha256: corpusDigest,
      pages_total: pages.length,
      recorded_responses: responses,
    },
    commands: {
      aux: auxRun.command,
      chrome: chromeRun.command,
    },
    aux: engineToJson(auxRun.report),
    chrome: engineToJson(chromeRun.report),
    comparison,
    gaps: [
      "Aux LCP is the single-snapshot first-paint candidate area/time (W3C LCP content types); Chrome reports its PerformanceObserver LCP entry.",
      "Chrome CPU/RSS are sampled from the process tree every 20 ms; Aux CPU/RSS come from /usr/bin/time process rusage.",
      "Aux loads each page through a fresh render_url client; Chrome reuses one tab and connection pool across the corpus.",
    ],
  };
  mkdirSync(dirname(options.out), { recursive: true });
  writeFileSync(options.out, `${JSON.stringify(report, null, 2)}\n`);
  const endedAt = nowRfc3339Utc();
  const chromeLoc = options.chromeBin
    ? { binaryPath: options.chromeBin, version: "explicit --chrome-bin" }
    : resolveChromeBinary(repoRoot);
  writeReceiptForFile(options.out, {
    gate: "perf/replay-300",
    repoRoot,
    binaryPath: options.auxBin,
    argv: [process.argv[0] ?? "node", ...process.argv.slice(1)],
    startedAt,
    endedAt,
    corpus: makeCorpus("replay-300", null, corpusDigest),
    selection: makeSelection("full", null, pages.length),
    counts: makeCounts({
      pass: auxRun.report.pagesSucceeded,
      fail: auxRun.report.pagesFailed,
    }),
    timeoutMs: options.timeoutMs,
    processModel: "multi-process-sandboxed",
    reference: chromeRun.report.measured
      ? {
          name: "chrome-for-testing",
          version: chromeLoc ? chromeLoc.version : null,
          sha256:
            chromeLoc && existsSync(chromeLoc.binaryPath) ? sha256File(chromeLoc.binaryPath) : null,
          flags: [],
        }
      : null,
    gitState,
  });
  const auxOk = auxRun.report.pagesFailed === 0;
  const chromeOk = chromeRun.report.measured && chromeRun.report.pagesFailed === 0;
  process.stdout.write(
    `replay-bench: aux ${auxRun.report.pagesSucceeded}/${auxRun.report.pagesTotal} pages, ` +
      `chrome ${chromeRun.report.measured ? `${chromeRun.report.pagesSucceeded}/${chromeRun.report.pagesTotal}` : "UNMEASURED"}, ` +
      `report ${options.out}\n`,
  );
  if (!chromeOk) {
    process.stderr.write(
      `replay-bench: Chrome is unmeasured or failed: ${chromeRun.report.reason || `${chromeRun.report.pagesFailed} pages failed`}\n`,
    );
    process.exitCode = 2;
    return;
  }
  if (!auxOk) {
    process.stderr.write(`replay-bench: ${auxRun.report.pagesFailed} Aux pages failed\n`);
    process.exitCode = 1;
  }
}

await main();
