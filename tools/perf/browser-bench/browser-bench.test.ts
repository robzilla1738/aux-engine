import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  parseJsonValue,
  requiredField,
} from "../../compat/json-schema.ts";
import { buildSuiteUrl, formatAuxResult, pollExpressionFor } from "./driver.ts";
import { startStaticServer } from "./server.ts";
import { checkAaBand, computeSuiteStats, computeTreeDigest, parseBenchPins } from "./stats.ts";

test("parseBenchPins accepts exact 40-hex commit SHAs and 64-hex digests", () => {
  const sample = `
[bench.speedometer]
suite = "Speedometer 3.1"
url = "https://github.com/WebKit/Speedometer"
revision = "${"a".repeat(40)}"
digest = "${"b".repeat(64)}"
entry = "index.html"
purpose = "test"
`;
  const pins = parseBenchPins(sample);
  assert.equal(pins.length, 1);
  assert.equal(pins[0].name, "speedometer");
  assert.equal(pins[0].revision, "a".repeat(40));
  assert.equal(pins[0].digest, "b".repeat(64));
});

test("parseBenchPins rejects floating branch revisions and missing digests", () => {
  assert.throws(
    () =>
      parseBenchPins(`
[bench.speedometer]
suite = "Speedometer 3.x"
url = "https://github.com/WebKit/Speedometer"
revision = "main-2026-11"
digest = "${"b".repeat(64)}"
entry = "index.html"
`),
    /non-pinned revision/,
  );
  assert.throws(
    () =>
      parseBenchPins(`
[bench.jetstream]
suite = "JetStream 3.0"
url = "https://github.com/WebKit/JetStream"
revision = "${"a".repeat(40)}"
digest = "short"
entry = "index.html"
`),
    /invalid digest/,
  );
});

test("checkAaBand passes tight A/A pairs and rejects drifted or noisy runs (negative control)", () => {
  const pass = checkAaBand([100.0, 100.4, 99.8, 100.2], [100.1, 100.0, 100.1, 100.0], 0.02);
  assert.equal(pass.pass, true, pass.reason);

  // Negative control: 10% systematic drift must fail the +/-2% band.
  const drifted = checkAaBand([110.0, 110.2, 109.8, 110.1], [100.0, 100.1, 99.9, 100.0], 0.02);
  assert.equal(drifted.pass, false, drifted.reason);

  // Negative control: wide variance around mean 1.0 must fail the +/-2% 95% CI.
  const noisy = checkAaBand([108, 92, 109, 91], [100, 100, 100, 100], 0.02);
  assert.equal(noisy.pass, false, noisy.reason);

  assert.throws(() => checkAaBand([100], [100], 0.02), /at least 2 pairs/);
  assert.throws(() => checkAaBand([0], [100], 0.02), /non-positive/);
  assert.throws(() => checkAaBand([Number.NaN], [100], 0.02), /non-finite/);
  assert.throws(() => checkAaBand([100], [100, 100], 0.02), /mismatched/);
});

test("computeSuiteStats returns exact summary statistics", () => {
  const stats = computeSuiteStats([10, 20, 30, 40]);
  assert.equal(stats.count, 4);
  assert.equal(stats.mean, 25);
  assert.equal(stats.median, 25);
  assert.equal(stats.min, 10);
  assert.equal(stats.max, 40);
});

test("static server serves expected MIME types and blocks path traversal", async () => {
  const dir = mkdtempSync(join(tmpdir(), "aux-bench-srv-"));
  writeFileSync(join(dir, "index.html"), "<!doctype html><p>ok</p>");
  writeFileSync(join(dir, "mod.mjs"), "export const x = 1;");
  writeFileSync(join(dir, "a.wasm"), new Uint8Array([0, 97, 115, 109]));
  const server = await startStaticServer(dir);
  try {
    const html = await fetch(`${server.baseUrl}/index.html`);
    assert.equal(html.status, 200);
    assert.match(html.headers.get("content-type") ?? "", /text\/html/);
    assert.equal(await html.text(), "<!doctype html><p>ok</p>");

    const js = await fetch(`${server.baseUrl}/mod.mjs`);
    assert.equal(js.status, 200);
    assert.match(js.headers.get("content-type") ?? "", /javascript/);

    const wasm = await fetch(`${server.baseUrl}/a.wasm`);
    assert.equal(wasm.status, 200);
    assert.equal(wasm.headers.get("content-type"), "application/wasm");

    const missing = await fetch(`${server.baseUrl}/missing.html`);
    assert.equal(missing.status, 404);

    // Raw HTTP request avoids URL normalization removing `..` segments.
    const traversalStatus = await new Promise<number>((resolveStatus, rejectStatus) => {
      const req = http.request(`${server.baseUrl}/..%2fetc%2fpasswd`, (res) => {
        res.resume();
        resolveStatus(res.statusCode ?? 0);
      });
      req.on("error", rejectStatus);
      req.end();
    });
    assert.equal(traversalStatus, 403);
  } finally {
    await server.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

function makePin(name: "speedometer" | "jetstream" | "motionmark", entry: string) {
  return {
    name,
    suite: name,
    url: "https://example.invalid",
    revision: "a".repeat(40),
    digest: "b".repeat(64),
    entry,
    purpose: "",
  };
}

test("buildSuiteUrl appends startAutomatically for Speedometer and JetStream only", () => {
  const base = "http://127.0.0.1:4321";
  assert.equal(
    buildSuiteUrl(base, makePin("speedometer", "index.html"), "iterationCount=2"),
    "http://127.0.0.1:4321/index.html?startAutomatically=true&iterationCount=2",
  );
  assert.equal(
    buildSuiteUrl(base, makePin("jetstream", "index.html"), ""),
    "http://127.0.0.1:4321/index.html?startAutomatically=true",
  );
  assert.equal(
    buildSuiteUrl(base, makePin("motionmark", "MotionMark/index.html"), ""),
    "http://127.0.0.1:4321/MotionMark/index.html",
  );
});

test("pollExpressionFor checks MotionMark results visibility before reading results getter", () => {
  const expr = pollExpressionFor("motionmark");
  const panelCheck = expr.indexOf('classList.contains("selected")');
  const resultsGetter = expr.indexOf("benchmarkRunnerClient?.results");
  assert.ok(panelCheck > 0 && resultsGetter > panelCheck);
});

test("formatAuxResult captures exact first error without fabricating a score", () => {
  const failed = formatAuxResult(
    "speedometer",
    1,
    null,
    "",
    "TypeError: Cannot read properties of undefined\nsecond line",
    120,
    null,
  );
  assert.equal(failed.ok, false);
  assert.equal(failed.score, null);
  assert.equal(failed.firstError, "TypeError: Cannot read properties of undefined");

  const withReportError = formatAuxResult(
    "jetstream",
    0,
    null,
    "",
    "",
    250,
    JSON.stringify({ errors: ["ReferenceError: JetStream is not defined", "other"] }),
  );
  assert.equal(withReportError.ok, false);
  assert.equal(withReportError.score, null);
  assert.equal(withReportError.firstError, "ReferenceError: JetStream is not defined");

  const withScriptError = formatAuxResult(
    "speedometer",
    0,
    null,
    "",
    "",
    250,
    JSON.stringify({ errors: [], script_error_messages: ["SyntaxError: Unexpected token"], console_messages: [] }),
  );
  assert.equal(withScriptError.ok, false);
  assert.equal(withScriptError.firstError, "SyntaxError: Unexpected token");

  const withConsoleError = formatAuxResult(
    "jetstream",
    0,
    null,
    "",
    "",
    250,
    JSON.stringify({ errors: [], script_error_messages: [], console_messages: ["Warn: non-standard", "Error: Error: Fetch failed"] }),
  );
  assert.equal(withConsoleError.ok, false);
  assert.equal(withConsoleError.firstError, "Error: Error: Fetch failed");

  const noDriver = formatAuxResult("motionmark", 0, null, "", "", 300, JSON.stringify({ errors: [] }));
  assert.equal(noDriver.ok, false);
  assert.equal(noDriver.score, null);
  assert.match(noDriver.firstError ?? "", /does not finish/);
});

test("provision-corpora verifies [bench.*] tree digest and rejects tampering", () => {
  const root = mkdtempSync(join(tmpdir(), "aux-bench-prov-"));
  const corpora = join(root, "corpora");
  const benchDir = join(corpora, "benches", "speedometer");
  mkdirSync(benchDir, { recursive: true });
  try {
    const gitEnv = {
      ...process.env,
      GIT_CONFIG_GLOBAL: "/dev/null",
      GIT_CONFIG_NOSYSTEM: "1",
    };
    const git = (...args: string[]) =>
      execFileSync("git", args, { cwd: benchDir, env: gitEnv, encoding: "utf8" }).trim();
    git("init", "-q");
    writeFileSync(join(benchDir, "index.html"), "<!doctype html><title>bench</title>");
    git("add", "index.html");
    git("-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "init");
    const rev = git("rev-parse", "HEAD");
    const digest = computeTreeDigest(benchDir);
    writeFileSync(
      join(root, "corpus-pins.toml"),
      `[bench.speedometer]\nsuite = "Speedometer 3.1"\nurl = "file:///unused"\nrevision = "${rev}"\ndigest = "${digest}"\nentry = "index.html"\n`,
    );
    const provisionScript = resolve("tools/ci/provision-corpora.ts");
    const okRun = spawnSync(
      "node",
      [provisionScript, "--benches-only", "--verify-only", "--corpora-root", corpora, "--out", join(root, "ok.json")],
      { cwd: root, encoding: "utf8" },
    );
    assert.equal(okRun.status, 0, okRun.stderr);

    // Tamper one byte: verify-only must fail non-zero.
    writeFileSync(join(benchDir, "index.html"), "<!doctype html><title>tampered</title>");
    const badRun = spawnSync(
      "node",
      [provisionScript, "--benches-only", "--verify-only", "--corpora-root", corpora, "--out", join(root, "bad.json")],
      { cwd: root, encoding: "utf8" },
    );
    assert.equal(badRun.status, 1, "tampered bench checkout must fail digest check");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("cli propagates Aux failure to suite.ok, receipt counts, and exit code, and rejects aa --runs 1", () => {
  const root = mkdtempSync(join(tmpdir(), "aux-bench-cli-"));
  const repoDir = join(root, "repo");
  const corpora = join(root, "corpora");
  const benchDir = join(corpora, "benches", "speedometer");
  const fakeAux = join(root, "fake-aux.sh");
  const outPath = join(root, "aux-fail.json");
  const receiptPath = join(root, "aux-fail.receipt.json");
  mkdirSync(repoDir, { recursive: true });
  mkdirSync(benchDir, { recursive: true });
  try {
    const gitEnv = {
      ...process.env,
      GIT_CONFIG_GLOBAL: "/dev/null",
      GIT_CONFIG_NOSYSTEM: "1",
    };
    const gitIn = (cwd: string, ...args: string[]) =>
      execFileSync("git", args, { cwd, env: gitEnv, encoding: "utf8" }).trim();

    gitIn(benchDir, "init", "-q");
    writeFileSync(join(benchDir, "index.html"), "<!doctype html><title>sp</title>");
    gitIn(benchDir, "add", "index.html");
    gitIn(benchDir, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "init");
    const rev = gitIn(benchDir, "rev-parse", "HEAD");
    const digest = computeTreeDigest(benchDir);

    gitIn(repoDir, "init", "-q");
    writeFileSync(
      join(repoDir, "corpus-pins.toml"),
      `[bench.speedometer]\nsuite = "Speedometer 3.1"\nurl = "file:///unused"\nrevision = "${rev}"\ndigest = "${digest}"\nentry = "index.html"\n`,
    );
    gitIn(repoDir, "add", "corpus-pins.toml");
    gitIn(repoDir, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid", "commit", "-qm", "init");

    writeFileSync(fakeAux, "#!/bin/sh\necho 'simulated aux error' >&2\nexit 1\n");
    chmodSync(fakeAux, 0o755);

    const cliScript = resolve("tools/perf/browser-bench/cli.ts");
    const aaOne = spawnSync(
      "node",
      [cliScript, "--suite", "speedometer", "--mode", "aa", "--runs", "1", "--out", outPath],
      { cwd: repoDir, encoding: "utf8" },
    );
    assert.notEqual(aaOne.status, 0);
    assert.match(aaOne.stderr, /--runs >= 2/);

    // Keep corpora and output outside repoDir so receipt provenance sees a clean tree.
    const failRun = spawnSync(
      "node",
      [
        cliScript,
        "--suite",
        "speedometer",
        "--mode",
        "aux",
        "--corpora-root",
        corpora,
        "--aux-bin",
        fakeAux,
        "--out",
        outPath,
        "--emit-receipt",
      ],
      { cwd: repoDir, encoding: "utf8" },
    );
    assert.equal(failRun.status, 1, `expected exit 1, got ${String(failRun.status)}: ${failRun.stderr}`);

    const report = asObject(parseJsonValue(readFileSync(outPath, "utf8"), "aux-fail.json"), "report");
    assert.equal(asBoolean(requiredField(report, "ok", "report"), "report.ok"), false);
    const suites = asArray(requiredField(report, "suites", "report"), "report.suites");
    assert.equal(suites.length, 1);
    const suite = asObject(suites[0], "report.suites[0]");
    assert.equal(asBoolean(requiredField(suite, "ok", "suite"), "suite.ok"), false);
    const aux = asObject(requiredField(suite, "aux", "suite"), "suite.aux");
    assert.equal(asBoolean(requiredField(aux, "ok", "aux"), "aux.ok"), false);
    assert.equal(asString(requiredField(aux, "firstError", "aux"), "aux.firstError"), "simulated aux error");

    const receipt = asObject(
      parseJsonValue(readFileSync(receiptPath, "utf8"), "aux-fail.receipt.json"),
      "receipt",
    );
    const counts = asObject(requiredField(receipt, "counts", "receipt"), "receipt.counts");
    assert.equal(asNumber(requiredField(counts, "total", "counts"), "counts.total"), 1);
    assert.equal(asNumber(requiredField(counts, "executed", "counts"), "counts.executed"), 1);
    assert.equal(asNumber(requiredField(counts, "pass", "counts"), "counts.pass"), 0);
    assert.equal(asNumber(requiredField(counts, "fail", "counts"), "counts.fail"), 1);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
