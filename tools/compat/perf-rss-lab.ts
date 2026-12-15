// Preview Performance, Peak RSS, Idle CPU, and 500-Op Stability Stress Benchmark.
// Compares release Aux Engine (`ae-shell-headless`, `ae-shell`) against Chrome for Testing
// on the exact same macOS arm64 host. All temp artifacts live under CARGO_TARGET_DIR.

import { execFileSync, spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { resolveAuxHeadlessBinary } from "./aux-runner.ts";
import { ChromeOracle, resolveChromeForTestingBinary } from "./cdp-oracle.ts";
import { asNumber, asObject, optionalNumber, parseJsonValue } from "./json-schema.ts";

interface TimedProcMetrics {
  ok: boolean;
  exitCode: number | null;
  wallMs: number;
  userMs: number;
  sysMs: number;
  maxRssBytes: number;
  peakFootprintBytes: number;
  stdout: string;
  stderr: string;
}

interface TargetBenchmark {
  target: string;
  auxColdMs: number;
  auxWarmMedianMs: number;
  auxWarmP95Ms: number;
  auxPipelineMedianUs: number;
  auxPeakRssMb: number;
  chromeColdMs: number;
  chromeWarmMedianMs: number;
  chromeBrowserOnlyPeakRssMb: number;
  chromeProcessTreeRssMb: number;
  auxVsChromeTreeRssPct: number;
}

interface WindowSample {
  ok: boolean;
  wallMs: number;
  userMs: number;
  sysMs: number;
  maxRssMb: number;
  framesPresented: number;
}

interface StressResult {
  serveOpsTotal: number;
  serveOpsSucceeded: number;
  serveElapsedMs: number;
  serveOpsPerSec: number;
  serveMaxRssMb: number;
  navRendersTotal: number;
  navRendersSucceeded: number;
  navFirst10MedianMs: number;
  navLast10MedianMs: number;
  navFirst10MedianRssMb: number;
  navLast10MedianRssMb: number;
  crashes: number;
}

function median(values: number[]): number {
  if (values.length === 0) return 0;
  const sorted = [...values].toSorted((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  if (sorted.length % 2 === 1) return sorted[mid];
  return (sorted[mid - 1] + sorted[mid]) / 2;
}

function percentile95(values: number[]): number {
  if (values.length === 0) return 0;
  const sorted = [...values].toSorted((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1);
  return sorted[idx];
}

function round1(val: number): number {
  return Math.round(val * 10) / 10;
}

interface ParsedTimeL {
  userMs: number;
  sysMs: number;
  maxRssBytes: number;
  peakFootprintBytes: number;
}

interface ReplayTelemetry {
  startupUs: number;
  spareAssignUs: number;
  framesComposited: number;
  maxFrameTimeUs: number;
  scheduledRefreshHz: number;
  missedDeadlines: number;
  totalCommittedBytes: number;
}

interface NativeWindowSummary {
  available: boolean;
  cold1500ms: WindowSample | null;
  warm1500ms: WindowSample | null;
  hold4000ms: WindowSample | null;
  estimatedIdleCpuMsPerSec: number;
  replayTelemetry: ReplayTelemetry | null;
}

function parseTimeL(stderr: string): ParsedTimeL {
  const timeMatch = /([\d.]+)\s+real\s+([\d.]+)\s+user\s+([\d.]+)\s+sys/.exec(stderr);
  const rssMatch = /(\d+)\s+maximum resident set size/.exec(stderr);
  const peakMatch = /(\d+)\s+peak memory footprint/.exec(stderr);
  return {
    userMs: timeMatch ? Math.round(Number(timeMatch[2]) * 1000) : 0,
    sysMs: timeMatch ? Math.round(Number(timeMatch[3]) * 1000) : 0,
    maxRssBytes: rssMatch ? Number(rssMatch[1]) : 0,
    peakFootprintBytes: peakMatch ? Number(peakMatch[1]) : 0,
  };
}

function runTimed(cmd: string, args: string[], timeoutMs = 45_000): TimedProcMetrics {
  const started = performance.now();
  const useMacTime = process.platform === "darwin" && existsSync("/usr/bin/time");
  const execCmd = useMacTime ? "/usr/bin/time" : cmd;
  const execArgs = useMacTime ? ["-l", cmd, ...args] : args;

  const res = spawnSync(execCmd, execArgs, {
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 16 * 1024 * 1024,
  });
  const wallMs = Math.round(performance.now() - started);
  const stderr = (res.stderr ?? "").toString();
  const stdout = (res.stdout ?? "").toString();
  const parsed = useMacTime
    ? parseTimeL(stderr)
    : { userMs: 0, sysMs: 0, maxRssBytes: 0, peakFootprintBytes: 0 };

  return {
    ok: res.status === 0 && !res.error && res.signal === null,
    exitCode: res.status,
    wallMs,
    userMs: parsed.userMs,
    sysMs: parsed.sysMs,
    maxRssBytes: parsed.maxRssBytes,
    peakFootprintBytes: parsed.peakFootprintBytes,
    stdout,
    stderr,
  };
}

function measureProcessTreeRssMb(needle: string): number {
  try {
    const out = execFileSync("ps", ["-Ao", "pid=,rss=,command="], { encoding: "utf8" });
    let totalKb = 0;
    for (const line of out.split("\n")) {
      if (!line.includes(needle)) continue;
      const match = /^\s*\d+\s+(\d+)\s+/.exec(line);
      if (match) totalKb += Number(match[1]);
    }
    return round1(totalKb / 1024);
  } catch {
    return 0;
  }
}

function readElapsedUs(reportPath: string): number {
  if (!existsSync(reportPath)) return 0;
  try {
    const parsed = asObject(parseJsonValue(readFileSync(reportPath, "utf8"), reportPath), reportPath);
    return optionalNumber(parsed, "elapsed_us", 0);
  } catch {
    return 0;
  }
}

async function benchmarkTarget(
  auxBin: string,
  chromeBin: string,
  targetName: string,
  auxInput: string,
  chromeUrl: string,
  workDir: string,
  warmRuns: number,
): Promise<TargetBenchmark> {
  const auxRuns: TimedProcMetrics[] = [];
  const auxPipelineUs: number[] = [];
  for (let i = 0; i <= warmRuns; i++) {
    const png = join(workDir, `${targetName}.aux.${i}.png`);
    const rep = join(workDir, `${targetName}.aux.${i}.json`);
    const res = runTimed(auxBin, ["render", auxInput, png, "--width", "1280", "--height", "800", "--report", rep]);
    auxRuns.push(res);
    auxPipelineUs.push(readElapsedUs(rep));
  }

  const chromeRuns: TimedProcMetrics[] = [];
  for (let i = 0; i <= Math.min(2, warmRuns); i++) {
    const prof = join(workDir, `chrome-prof-${targetName}-${i}`);
    rmSync(prof, { recursive: true, force: true });
    mkdirSync(prof, { recursive: true });
    const png = join(workDir, `${targetName}.chrome.${i}.png`);
    const res = runTimed(chromeBin, [
      "--headless=new",
      "--disable-gpu",
      "--hide-scrollbars",
      "--no-first-run",
      "--no-default-browser-check",
      `--user-data-dir=${prof}`,
      "--force-device-scale-factor=1",
      "--window-size=1280,800",
      `--screenshot=${png}`,
      chromeUrl,
    ]);
    chromeRuns.push(res);
    rmSync(prof, { recursive: true, force: true });
  }

  // Also measure live multi-process Chrome RSS tree while page is resident in CDP.
  const treeProf = join(workDir, `chrome-tree-${targetName}`);
  const oracle = new ChromeOracle(chromeBin, treeProf);
  await oracle.start();
  let treeRssMb = 0;
  try {
    await oracle.capturePage(chromeUrl, 1280, 800, join(workDir, `${targetName}.tree.png`), 20_000);
    treeRssMb = measureProcessTreeRssMb(treeProf);
  } finally {
    await oracle.stop();
  }

  const auxWarm = auxRuns.slice(1).map((r) => r.wallMs);
  const chromeWarm = chromeRuns.slice(1).map((r) => r.wallMs);
  const auxPeakMb = round1(Math.max(...auxRuns.map((r) => r.maxRssBytes)) / (1024 * 1024));
  const chromeBrowserMb = round1(Math.max(...chromeRuns.map((r) => r.maxRssBytes)) / (1024 * 1024));
  const effectiveChromeMb = Math.max(chromeBrowserMb, treeRssMb);

  return {
    target: targetName,
    auxColdMs: auxRuns[0]?.wallMs ?? 0,
    auxWarmMedianMs: Math.round(median(auxWarm)),
    auxWarmP95Ms: Math.round(percentile95(auxWarm)),
    auxPipelineMedianUs: Math.round(median(auxPipelineUs.slice(1))),
    auxPeakRssMb: auxPeakMb,
    chromeColdMs: chromeRuns[0]?.wallMs ?? 0,
    chromeWarmMedianMs: Math.round(median(chromeWarm)),
    chromeBrowserOnlyPeakRssMb: chromeBrowserMb,
    chromeProcessTreeRssMb: treeRssMb,
    auxVsChromeTreeRssPct: effectiveChromeMb > 0 ? round1((auxPeakMb / effectiveChromeMb) * 100) : 0,
  };
}

function measureNativeWindow(shellBin: string, fixturePath: string, timeoutMs: number): WindowSample {
  const res = runTimed(shellBin, ["window", fixturePath, "--timeout-ms", String(timeoutMs)], timeoutMs + 10_000);
  const framesMatch = /frames_presented=(\d+)/.exec(`${res.stdout}\n${res.stderr}`);
  return {
    ok: res.ok,
    wallMs: res.wallMs,
    userMs: res.userMs,
    sysMs: res.sysMs,
    maxRssMb: round1(res.maxRssBytes / (1024 * 1024)),
    framesPresented: framesMatch ? Number(framesMatch[1]) : 0,
  };
}

async function runServe450Stress(auxBin: string): Promise<{
  succeeded: number;
  elapsedMs: number;
  maxRssMb: number;
}> {
  const lines: string[] = [];
  for (let i = 1; i <= 450; i++) {
    const mode = i % 3;
    const expr =
      mode === 0
        ? `(() => { const d = document.createElement('div'); d.id = 'n${i}'; d.setAttribute('data-k', '${i}'); document.body.appendChild(d); return document.querySelectorAll('div').length; })()`
        : mode === 1
          ? `(() => { const arr = [${i}, ${i + 1}, ${i + 2}]; return arr.map((x) => x * 2).reduce((a, b) => a + b, 0); })()`
          : `JSON.stringify({ idx: ${i}, title: document.title, count: document.body ? document.body.children.length : 0 })`;
    lines.push(JSON.stringify({ id: i, expression: expr }));
  }

  const started = performance.now();
  const useMacTime = process.platform === "darwin" && existsSync("/usr/bin/time");
  const proc = spawn(useMacTime ? "/usr/bin/time" : auxBin, useMacTime ? ["-l", auxBin, "serve"] : ["serve"], {
    stdio: ["pipe", "pipe", "pipe"],
  });

  let stdout = "";
  let stderr = "";
  proc.stdout.on("data", (chunk: Buffer) => {
    stdout += chunk.toString("utf8");
  });
  proc.stderr.on("data", (chunk: Buffer) => {
    stderr += chunk.toString("utf8");
  });

  proc.stdin.write(`${lines.join("\n")}\n`);
  proc.stdin.end();

  await new Promise<void>((resolveDone, rejectDone) => {
    const timer = setTimeout(() => {
      proc.kill("SIGKILL");
      rejectDone(new Error("serve 450-op stress timed out"));
    }, 60_000);
    proc.once("close", () => {
      clearTimeout(timer);
      resolveDone();
    });
  });

  const elapsedMs = Math.round(performance.now() - started);
  let succeeded = 0;
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed.startsWith("{")) continue;
    try {
      const parsed = asObject(parseJsonValue(trimmed, "serve-line"), "serve-line");
      if (parsed.result !== undefined && parsed.error === undefined) succeeded++;
    } catch {
      // ignore non-json summary line
    }
  }
  const timeMetrics = useMacTime ? parseTimeL(stderr) : { maxRssBytes: 0 };
  return {
    succeeded,
    elapsedMs,
    maxRssMb: round1(timeMetrics.maxRssBytes / (1024 * 1024)),
  };
}

async function run500OpStabilityStress(
  auxBin: string,
  repoRoot: string,
  workDir: string,
): Promise<StressResult> {
  const serveRes = await runServe450Stress(auxBin);

  const navTargets = [
    join(repoRoot, "tools/compat/fixtures/pages/article.html"),
    join(repoRoot, "tools/compat/fixtures/pages/cart.html"),
    join(repoRoot, "tools/compat/fixtures/pages/dashboard.html"),
    join(repoRoot, "tools/compat/fixtures/pages/gallery.html"),
    join(repoRoot, "tools/compat/interaction-fixtures/forms.html"),
    join(repoRoot, "tools/compat/interaction-fixtures/links.html"),
    join(repoRoot, "tools/compat/interaction-fixtures/focus.html"),
    join(repoRoot, "tools/compat/interaction-fixtures/scroll.html"),
    join(repoRoot, "tools/compat/interaction-fixtures/spa-state.html"),
    "https://example.com",
  ];

  const navWallMs: number[] = [];
  const navRssMb: number[] = [];
  let navSucceeded = 0;
  let crashes = 0;

  for (let i = 0; i < 50; i++) {
    const target = navTargets[i % navTargets.length];
    const png = join(workDir, `stress-${i}.png`);
    const rep = join(workDir, `stress-${i}.json`);
    const res = runTimed(auxBin, ["render", target, png, "--width", "1280", "--height", "800", "--report", rep], 20_000);
    if (res.ok) navSucceeded++;
    else if (res.exitCode === null) crashes++;
    navWallMs.push(res.wallMs);
    navRssMb.push(round1(res.maxRssBytes / (1024 * 1024)));
  }

  return {
    serveOpsTotal: 450,
    serveOpsSucceeded: serveRes.succeeded,
    serveElapsedMs: serveRes.elapsedMs,
    serveOpsPerSec: serveRes.elapsedMs > 0 ? Math.round((serveRes.succeeded / serveRes.elapsedMs) * 1000) : 0,
    serveMaxRssMb: serveRes.maxRssMb,
    navRendersTotal: 50,
    navRendersSucceeded: navSucceeded,
    navFirst10MedianMs: Math.round(median(navWallMs.slice(0, 10))),
    navLast10MedianMs: Math.round(median(navWallMs.slice(-10))),
    navFirst10MedianRssMb: round1(median(navRssMb.slice(0, 10))),
    navLast10MedianRssMb: round1(median(navRssMb.slice(-10))),
    crashes,
  };
}

async function main(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const auxHeadless = resolveAuxHeadlessBinary(repoRoot);
  const chromeInfo = resolveChromeForTestingBinary(repoRoot);
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target-compat-lab");
  const aeShellRelease = join(targetDir, "release/ae-shell");
  const workDir = join(targetDir, "perf-lab-run");
  rmSync(workDir, { recursive: true, force: true });
  mkdirSync(workDir, { recursive: true });

  const articleHtml = join(repoRoot, "tools/compat/fixtures/pages/article.html");
  const benchmarks: TargetBenchmark[] = [
    await benchmarkTarget(
      auxHeadless,
      chromeInfo.binaryPath,
      "local-article",
      articleHtml,
      pathToFileURL(articleHtml).href,
      workDir,
      5,
    ),
    await benchmarkTarget(
      auxHeadless,
      chromeInfo.binaryPath,
      "live-example-com",
      "https://example.com",
      "https://example.com",
      workDir,
      3,
    ),
    await benchmarkTarget(
      auxHeadless,
      chromeInfo.binaryPath,
      "live-withaux-com",
      "https://withaux.com",
      "https://withaux.com",
      workDir,
      2,
    ),
  ];

  let nativeWindowSummary: NativeWindowSummary = {
    available: false,
    cold1500ms: null,
    warm1500ms: null,
    hold4000ms: null,
    estimatedIdleCpuMsPerSec: 0,
    replayTelemetry: null,
  };

  if (existsSync(aeShellRelease)) {
    const cold = measureNativeWindow(aeShellRelease, articleHtml, 1500);
    const warm = measureNativeWindow(aeShellRelease, articleHtml, 1500);
    const hold = measureNativeWindow(aeShellRelease, articleHtml, 4000);
    const cpuShort = warm.userMs + warm.sysMs;
    const cpuLong = hold.userMs + hold.sysMs;
    const idleCpuPerSec = round1(Math.max(0, cpuLong - cpuShort) / 2.5);

    let replayTelemetry: ReplayTelemetry | null = null;
    const rendererBin = join(targetDir, "release/ae-renderer");
    if (existsSync(rendererBin)) {
      const repOut = runTimed(aeShellRelease, [
        "replay",
        "--surface",
        "headless",
        "--renderer",
        rendererBin,
        "--json",
      ]);
      if (repOut.ok && repOut.stdout.trim().startsWith("{")) {
        const repObj = asObject(parseJsonValue(repOut.stdout, "replay.json"), "replay.json");
        if (repObj.telemetry !== undefined && repObj.telemetry !== null) {
          const tel = asObject(repObj.telemetry, "replay.telemetry");
          replayTelemetry = {
            startupUs: asNumber(tel.startup_us, "startup_us"),
            spareAssignUs: asNumber(tel.spare_assign_us, "spare_assign_us"),
            framesComposited: asNumber(tel.frames_composited, "frames_composited"),
            maxFrameTimeUs: asNumber(tel.max_frame_time_us, "max_frame_time_us"),
            scheduledRefreshHz: asNumber(tel.scheduled_refresh_hz, "scheduled_refresh_hz"),
            missedDeadlines: asNumber(tel.missed_deadlines, "missed_deadlines"),
            totalCommittedBytes: asNumber(tel.total_committed_bytes, "total_committed_bytes"),
          };
        }
      }
    }

    nativeWindowSummary = {
      available: true,
      cold1500ms: cold,
      warm1500ms: warm,
      hold4000ms: hold,
      estimatedIdleCpuMsPerSec: idleCpuPerSec,
      replayTelemetry,
    };
  }

  const stress = await run500OpStabilityStress(auxHeadless, repoRoot, workDir);

  const engineSha = (() => {
    try {
      return execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: repoRoot,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
    } catch {
      return "unknown";
    }
  })();
  const report = {
    schema: "aux-engine/preview-perf-rss-report@1",
    generatedAt: new Date().toISOString(),
    engineSha,
    host: { platform: process.platform, arch: process.arch },
    auxHeadlessBinary: "release/ae-shell-headless",
    chromeVersion: chromeInfo.version,
    targetBenchmarks: benchmarks,
    nativeWindow: nativeWindowSummary,
    stability500OpStress: stress,
  };

  let evidencePath = join(repoRoot, "evidence/compat-lab/perf-rss-baseline-2026-12-15.json");
  const args = process.argv.slice(2);
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--out" && i + 1 < args.length) {
      evidencePath = resolve(args[++i]);
    }
  }
  writeFileSync(evidencePath, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`Saved ${evidencePath}`);
  for (const b of benchmarks) {
    console.log(
      `[bench] ${b.target}: Aux warm=${b.auxWarmMedianMs}ms (RSS=${b.auxPeakRssMb}MB) vs Chrome warm=${b.chromeWarmMedianMs}ms (treeRSS=${b.chromeProcessTreeRssMb}MB, ratio=${b.auxVsChromeTreeRssPct}%)`,
    );
  }
  console.log(
    `[stress-500] serve=${stress.serveOpsSucceeded}/450 (${stress.serveOpsPerSec} ops/s, RSS=${stress.serveMaxRssMb}MB), nav=${stress.navRendersSucceeded}/50 (first10=${stress.navFirst10MedianMs}ms -> last10=${stress.navLast10MedianMs}ms, crashes=${stress.crashes})`,
  );
}

await main();
