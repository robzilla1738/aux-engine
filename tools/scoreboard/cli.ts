// CLI for the Moonshot 05 scoreboard.
//
// Usage (from the repository root):
//   node tools/scoreboard/cli.ts generate [--out path] [--status path]
//   node tools/scoreboard/cli.ts check [--out path] [--baseline-ref rev]
//
// generate writes the machine-readable dashboard and regenerated STATUS.md.
// check regenerates STATUS.md in memory and rejects regressions, parse errors,
// and stale generated status without modifying tracked files unless --out is
// explicitly supplied.

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { buildScoreboard } from "./engine.ts";
import type { ScoreboardDashboard } from "./model.ts";
import { loadScoreboardInputs } from "./receipts.ts";
import { renderStatus } from "./status.ts";

const COMMIT_PATTERN = /^[0-9a-f]{40}$/;

export interface CliOptions {
  command: "generate" | "check";
  root: string;
  tipSha: string;
  tipSource: string;
  out: string;
  status: string;
  template: string;
  baselineRef: string;
  writeStatus: boolean;
  checkStatus: boolean;
}

export interface BuildResult {
  dashboard: ScoreboardDashboard;
  statusText: string;
}

export interface CheckResult {
  exitCode: number;
  dashboard: ScoreboardDashboard;
  statusMatches: boolean;
}

export interface ScoreboardRunOptions {
  root: string;
  tipSha: string;
  tipSource: string;
  baselineRef: string;
  template: string;
}

export function buildDashboardAndStatus(options: ScoreboardRunOptions): BuildResult {
  const loaded = loadScoreboardInputs({
    repoRoot: options.root,
    tipSha: options.tipSha,
    baseRef: options.baselineRef,
  });
  const dashboard = buildScoreboard({
    loaded,
    tipSha: options.tipSha,
    tipSource: options.tipSource,
    baselineRef: options.baselineRef,
  });
  const templatePath = resolve(options.root, options.template);
  const template = readFileSync(templatePath, "utf8");
  const statusText = renderStatus(dashboard, template);
  return { dashboard, statusText };
}

function resolveGitTip(root: string): string {
  const result = spawnSync("git", ["-C", root, "rev-parse", "HEAD"], { encoding: "utf8" });
  if (result.status !== 0) {
    throw new Error("unable to resolve engine tip SHA with git; pass --tip-sha");
  }
  return result.stdout.trim().toLowerCase();
}

function parseArgs(argv: string[], defaultRoot: string): CliOptions {
  const commandRaw = argv[0];
  if (commandRaw !== "generate" && commandRaw !== "check") {
    throw new Error("usage: node tools/scoreboard/cli.ts <generate|check> [options]");
  }
  const command = commandRaw;
  let root = defaultRoot;
  let tipSha = "";
  let out = command === "generate" ? "evidence/moonshot05/scoreboard-dashboard.json" : "";
  let status = "docs/STATUS.md";
  let template = "docs/STATUS.template.md";
  let baselineRef = "";
  let writeStatus = command === "generate";
  let checkStatus = command === "check";
  for (let index = 1; index < argv.length; index++) {
    const arg = argv[index];
    const next = (): string => {
      const value = argv[index + 1];
      if (value === undefined) throw new Error(`missing value for ${arg ?? ""}`);
      index++;
      return value;
    };
    if (arg === "--root") root = next();
    else if (arg === "--tip-sha") tipSha = next();
    else if (arg === "--out") out = next();
    else if (arg === "--status") status = next();
    else if (arg === "--template") template = next();
    else if (arg === "--baseline-ref") baselineRef = next();
    else if (arg === "--no-status") writeStatus = false;
    else if (arg === "--no-check-status") checkStatus = false;
    else throw new Error(`unknown option '${arg ?? ""}'`);
  }
  const resolvedRoot = resolve(root);
  let resolvedTip = tipSha.trim().toLowerCase();
  let tipSource = "argument";
  if (resolvedTip.length === 0) {
    resolvedTip = resolveGitTip(resolvedRoot);
    tipSource = "git";
  }
  if (!COMMIT_PATTERN.test(resolvedTip)) {
    throw new Error(`engine tip SHA must be 40 lowercase hex characters: '${resolvedTip}'`);
  }
  return {
    command,
    root: resolvedRoot,
    tipSha: resolvedTip,
    tipSource,
    out,
    status,
    template,
    baselineRef,
    writeStatus,
    checkStatus,
  };
}

function writeOutput(path: string, content: string): void {
  if (path.length === 0) return;
  const full = resolve(path);
  mkdirSync(dirname(full), { recursive: true });
  writeFileSync(full, content, "utf8");
}

export function checkResult(options: CliOptions): CheckResult {
  const { dashboard, statusText } = buildDashboardAndStatus({
    root: options.root,
    tipSha: options.tipSha,
    tipSource: options.tipSource,
    baselineRef: options.baselineRef,
    template: options.template,
  });
  let statusMatches = true;
  if (options.checkStatus) {
    const statusPath = resolve(options.root, options.status);
    const committed = existsSync(statusPath) ? readFileSync(statusPath, "utf8") : "";
    statusMatches = committed === statusText;
  }
  let exitCode = 0;
  if (dashboard.regressions.length > 0 || dashboard.parseErrors.length > 0 || !statusMatches) {
    exitCode = 1;
  }
  return { exitCode, dashboard, statusMatches };
}

function printSummary(dashboard: ScoreboardDashboard): void {
  const counts = dashboard.summary.gateCounts;
  const pendingSuffix = counts.pending > 0 ? ` pending=${counts.pending}` : "";
  console.log(
    `scoreboard: tip=${dashboard.engineTipSha} receipts=${dashboard.summary.receiptCount} gates=${counts.pass}/${counts.fail}/${counts.unrun}/${counts.stale}/${counts.inconclusive}/${counts.unmeasured} (pass/fail/unrun/stale/inconclusive/unmeasured)${pendingSuffix} regressions=${dashboard.summary.regressionCount} failures=${dashboard.summary.failureCount} parseErrors=${dashboard.summary.parseErrorCount}`,
  );
}

function main(): void {
  let options: CliOptions;
  try {
    options = parseArgs(process.argv.slice(2), resolve(import.meta.dirname, "../.."));
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`scoreboard: ${message}`);
    process.exitCode = 2;
    return;
  }
  try {
    if (options.command === "generate") {
      const { dashboard, statusText } = buildDashboardAndStatus({
        root: options.root,
        tipSha: options.tipSha,
        tipSource: options.tipSource,
        baselineRef: options.baselineRef,
        template: options.template,
      });
      if (options.out.length > 0) {
        writeOutput(resolve(options.root, options.out), `${JSON.stringify(dashboard, null, 2)}\n`);
      }
      if (options.writeStatus && options.status.length > 0) {
        writeOutput(resolve(options.root, options.status), statusText);
      }
      printSummary(dashboard);
      if (dashboard.parseErrors.length > 0) {
        for (const error of dashboard.parseErrors) console.error(`scoreboard parse error: ${error}`);
        process.exitCode = 1;
      }
      return;
    }
    if (options.out.length > 0) {
      const { dashboard, statusText } = buildDashboardAndStatus({
        root: options.root,
        tipSha: options.tipSha,
        tipSource: options.tipSource,
        baselineRef: options.baselineRef,
        template: options.template,
      });
      writeOutput(resolve(options.root, options.out), `${JSON.stringify(dashboard, null, 2)}\n`);
      void statusText;
    }
    const result = checkResult(options);
    printSummary(result.dashboard);
    for (const error of result.dashboard.parseErrors) {
      console.error(`scoreboard parse error: ${error}`);
    }
    for (const regression of result.dashboard.regressions) {
      console.error(`scoreboard regression: ${regression.id}: ${regression.detail}`);
    }
    if (!result.statusMatches) {
      console.error(
        `scoreboard: ${options.status} is stale; run: node tools/scoreboard/cli.ts generate --root ${options.root}`,
      );
    }
    process.exitCode = result.exitCode;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`scoreboard: ${message}`);
    process.exitCode = 2;
  }
}

const invokedPath = process.argv[1] === undefined ? "" : resolve(process.argv[1]);
if (invokedPath === resolve(fileURLToPath(import.meta.url))) {
  main();
}
