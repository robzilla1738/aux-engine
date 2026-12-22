// Canonical `aux-engine/receipt/2` schema validator and emitter for TypeScript runners.
//
// Spec: Aux Engine ROADMAP §9.2 (`aux-engine/receipt/2`) and §9.3 (anti-gaming rules).
// Runners never store `verdict`; the scoreboard computes it from `selection`,
// `counts`, clean provenance, and diagnostics.

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { platform, release as osRelease } from "node:os";
import { basename, dirname, join } from "node:path";

import {
  asArray,
  asBoolean,
  asNumber,
  asObject,
  asString,
  parseJsonValue,
  tagOf,
  type JsonObject,
  type JsonValue,
} from "../compat/json-schema.ts";

export const RECEIPT_SCHEMA_V2 = "aux-engine/receipt/2";

const REQUIRED_TOP_LEVEL_KEYS = [
  "schema",
  "gate",
  "runId",
  "engineSha",
  "dirty",
  "treeHash",
  "binarySha256",
  "buildProfile",
  "rustc",
  "rustflags",
  "argv",
  "toolSha",
  "startedAt",
  "endedAt",
  "host",
  "corpus",
  "selection",
  "counts",
  "tolerance",
  "timeoutMs",
  "processModel",
  "reference",
  "design",
  "estimate",
  "aa",
  "rawSamples",
] as const;

const SHA1_PATTERN = /^[0-9a-f]{40}$/u;
const SHA256_PATTERN = /^[0-9a-f]{64}$/u;
const RFC3339_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/u;

export interface ReceiptHost {
  cpu: string | null;
  gpu: string | null;
  ramBytes: number | null;
  os: string;
  kernel: string | null;
  governor: string | null;
  virtualized: boolean | null;
}

export interface ReceiptCorpus {
  name: string;
  revision: string | null;
  digest: string | null;
  patchDigest: string | null;
}

export type SelectionKind = "full" | "subset";

export interface ReceiptSelection {
  kind: SelectionKind;
  expression: string | null;
  inventoryCount: number | null;
}

export interface ReceiptCounts {
  total: number;
  executed: number;
  pass: number;
  fail: number;
  error: number;
  timeout: number;
  crash: number;
  skip: number;
  unrun: number;
  manual: number;
}

export interface ReceiptReference {
  name: string;
  version: string | null;
  sha256: string | null;
  flags: string[];
}

export interface ReceiptDesign {
  runs: number | null;
  launches: number | null;
  order: string | null;
  seed: string | number | null;
}

export interface ReceiptEstimate {
  metric: string;
  value: number | null;
  ciLow: number | null;
  ciHigh: number | null;
  method: string | null;
}

export interface ReceiptAa {
  ciLow: number | null;
  ciHigh: number | null;
}

export interface ReceiptRawSamples {
  path: string;
  sha256: string;
}

export interface ReceiptV2 {
  schema: typeof RECEIPT_SCHEMA_V2;
  gate: string;
  runId: string;
  engineSha: string;
  dirty: false;
  treeHash: string;
  binarySha256: string;
  buildProfile: string;
  rustc: string | null;
  rustflags: string | null;
  argv: string[];
  toolSha: string | null;
  startedAt: string;
  endedAt: string;
  host: ReceiptHost;
  corpus: ReceiptCorpus;
  selection: ReceiptSelection;
  counts: ReceiptCounts;
  tolerance: JsonValue;
  timeoutMs: number | null;
  processModel: string;
  reference: ReceiptReference | null;
  design: ReceiptDesign | null;
  estimate: ReceiptEstimate | null;
  aa: ReceiptAa | null;
  rawSamples: ReceiptRawSamples;
}

export interface GitState {
  engineSha: string;
  treeHash: string;
  dirty: boolean;
}

export interface EmitReceiptOptions {
  gate: string;
  repoRoot: string;
  binaryPath: string;
  argv: string[];
  startedAt: string;
  endedAt: string;
  corpus: ReceiptCorpus;
  selection: ReceiptSelection;
  counts: ReceiptCounts;
  processModel: string;
  tolerance?: JsonValue;
  timeoutMs?: number | null;
  reference?: ReceiptReference | null;
  design?: ReceiptDesign | null;
  estimate?: ReceiptEstimate | null;
  aa?: ReceiptAa | null;
  gitState?: GitState;
}

export function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

export function nowRfc3339Utc(): string {
  return new Date().toISOString().replace(/\.\d{3}Z$/u, "Z");
}

export function receiptPathFor(reportPath: string): string {
  const name = basename(reportPath);
  const receiptName =
    name.endsWith(".json") && name.length > 5
      ? `${name.slice(0, -5)}.receipt.json`
      : `${name}.receipt.json`;
  return join(dirname(reportPath), receiptName);
}

export function makeCorpus(
  name: string,
  revision: string | null = null,
  digest: string | null = null,
  patchDigest: string | null = null,
): ReceiptCorpus {
  return { name, revision, digest, patchDigest };
}

export function makeSelection(
  kind: SelectionKind,
  expression: string | null,
  inventoryCount: number | null,
): ReceiptSelection {
  return { kind, expression, inventoryCount };
}

export function makeCounts(partial: Partial<ReceiptCounts>): ReceiptCounts {
  const pass = partial.pass ?? 0;
  const fail = partial.fail ?? 0;
  const error = partial.error ?? 0;
  const timeout = partial.timeout ?? 0;
  const crash = partial.crash ?? 0;
  const skip = partial.skip ?? 0;
  const unrun = partial.unrun ?? 0;
  const manual = partial.manual ?? 0;
  const executed = pass + fail + error + timeout + crash;
  const total = executed + skip + unrun + manual;
  return { total, executed, pass, fail, error, timeout, crash, skip, unrun, manual };
}

function commandLine(cmd: string, args: string[], cwd?: string): string | null {
  try {
    const out = execFileSync(cmd, args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return out.length > 0 ? out : null;
  } catch {
    return null;
  }
}

export function probeGit(repoRoot: string): GitState {
  const engineSha = execFileSync("git", ["rev-parse", "HEAD"], {
    cwd: repoRoot,
    encoding: "utf8",
  }).trim();
  const treeHash = execFileSync("git", ["rev-parse", "HEAD^{tree}"], {
    cwd: repoRoot,
    encoding: "utf8",
  }).trim();
  const status = execFileSync(
    "git",
    ["status", "--porcelain", "--untracked-files=normal"],
    { cwd: repoRoot, encoding: "utf8" },
  ).trim();
  return { engineSha, treeHash, dirty: status.length > 0 };
}

export function probeHost(): ReceiptHost {
  const rawPlatform = platform();
  const osName = rawPlatform === "darwin" ? "macos" : rawPlatform === "win32" ? "windows" : rawPlatform;
  const kernel = osRelease() || null;
  let cpu: string | null = null;
  let gpu: string | null = null;
  let ramBytes: number | null = null;
  let governor: string | null = null;
  let virtualized: boolean | null = null;

  if (osName === "macos") {
    cpu = commandLine("sysctl", ["-n", "machdep.cpu.brand_string"]);
    const ramText = commandLine("sysctl", ["-n", "hw.memsize"]);
    if (ramText !== null && /^\d+$/u.test(ramText)) {
      const parsed = Number(ramText);
      if (Number.isSafeInteger(parsed) && parsed > 0) ramBytes = parsed;
    }
    const hv = commandLine("sysctl", ["-n", "kern.hv_vmm_present"]);
    if (hv === "0" || hv === "1") virtualized = hv === "1";
    const ioreg = commandLine("ioreg", ["-r", "-d", "1", "-c", "IOAccelerator"]);
    if (ioreg !== null) {
      for (const line of ioreg.split("\n")) {
        const trimmed = line.trim();
        if (trimmed.startsWith('"model" = "') && trimmed.endsWith('"')) {
          const model = trimmed.slice('"model" = "'.length, -1);
          if (model.length > 0) {
            gpu = model;
            break;
          }
        }
      }
    }
  } else if (osName === "linux") {
    if (existsSync("/proc/cpuinfo")) {
      const text = readFileSync("/proc/cpuinfo", "utf8");
      const lines = text.split("\n");
      for (const line of lines) {
        if (line.startsWith("model name") && line.includes(":")) {
          const value = line.slice(line.indexOf(":") + 1).trim();
          if (value.length > 0) {
            cpu = value;
            break;
          }
        }
      }
      virtualized = lines.some((line) => line.startsWith("flags") && line.includes(" hypervisor"));
    }
    if (existsSync("/proc/meminfo")) {
      for (const line of readFileSync("/proc/meminfo", "utf8").split("\n")) {
        if (line.startsWith("MemTotal:")) {
          const parts = line.trim().split(/\s+/u);
          if (parts.length >= 2 && /^\d+$/u.test(parts[1] ?? "")) {
            const bytes = Number(parts[1]) * 1024;
            if (Number.isSafeInteger(bytes) && bytes > 0) ramBytes = bytes;
          }
          break;
        }
      }
    }
    const govPath = "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor";
    if (existsSync(govPath)) {
      const value = readFileSync(govPath, "utf8").trim();
      governor = value.length > 0 ? value : null;
    }
  }
  return { cpu, gpu, ramBytes, os: osName, kernel, governor, virtualized };
}

function detectBuildProfile(binaryPath: string): string {
  const normalized = binaryPath.replaceAll("\\", "/");
  for (const profile of ["release-pgo", "dist", "release", "debug"]) {
    if (normalized.includes(`/${profile}/`)) return profile;
  }
  if (/\.(?:py|ts|js|sh)$/u.test(normalized)) return "script";
  return "unknown";
}

function reqField(obj: JsonObject, key: string, context: string): JsonValue {
  if (!Object.hasOwn(obj, key)) {
    throw new Error(`${context}: missing required field '${key}'`);
  }
  const value = obj[key];
  if (value === undefined) throw new Error(`${context}: missing required field '${key}'`);
  return value;
}

function reqNonEmptyString(obj: JsonObject, key: string, context: string): string {
  const value = asString(reqField(obj, key, context), `${context}.${key}`);
  if (value.trim().length === 0) throw new Error(`${context}.${key}: must not be empty`);
  return value;
}

function optNonEmptyString(obj: JsonObject, key: string, context: string): string | null {
  const value = reqField(obj, key, context);
  if (value === null) return null;
  const text = asString(value, `${context}.${key}`);
  if (text.trim().length === 0) throw new Error(`${context}.${key}: must not be empty`);
  return text;
}

function optString(obj: JsonObject, key: string, context: string): string | null {
  const value = reqField(obj, key, context);
  if (value === null) return null;
  return asString(value, `${context}.${key}`);
}

function reqHex(obj: JsonObject, key: string, pattern: RegExp, label: string, context: string): string {
  const text = reqNonEmptyString(obj, key, context);
  if (!pattern.test(text)) throw new Error(`${context}.${key}: expected ${label}`);
  return text;
}

function optHex(
  obj: JsonObject,
  key: string,
  pattern: RegExp,
  label: string,
  context: string,
): string | null {
  const text = optNonEmptyString(obj, key, context);
  if (text !== null && !pattern.test(text)) throw new Error(`${context}.${key}: expected ${label}`);
  return text;
}

function reqInt(obj: JsonObject, key: string, context: string, positive = false): number {
  const raw = reqField(obj, key, context);
  if (tagOf(raw) !== "[object Number]") {
    throw new Error(
      `${context}.${key}: expected a ${positive ? "positive" : "non-negative"} integer`,
    );
  }
  const value = asNumber(raw, `${context}.${key}`);
  if (!Number.isSafeInteger(value) || value < 0 || (positive && value === 0)) {
    throw new Error(
      `${context}.${key}: expected a ${positive ? "positive" : "non-negative"} integer`,
    );
  }
  return value;
}

function optInt(obj: JsonObject, key: string, context: string, positive = false): number | null {
  const value = reqField(obj, key, context);
  if (value === null) return null;
  return reqInt(obj, key, context, positive);
}

function optFiniteNumber(obj: JsonObject, key: string, context: string): number | null {
  const value = reqField(obj, key, context);
  if (value === null) return null;
  return asNumber(value, `${context}.${key}`);
}

function optBool(obj: JsonObject, key: string, context: string): boolean | null {
  const value = reqField(obj, key, context);
  if (value === null) return null;
  return asBoolean(value, `${context}.${key}`);
}

function reqStringArray(
  obj: JsonObject,
  key: string,
  context: string,
  nonEmpty: boolean,
): string[] {
  const items = asArray(reqField(obj, key, context), `${context}.${key}`);
  if (nonEmpty && items.length === 0) throw new Error(`${context}.${key}: must not be empty`);
  return items.map((item, index) => asString(item, `${context}.${key}[${index}]`));
}

function parseTimestampMs(text: string, where: string): number {
  if (!RFC3339_PATTERN.test(text)) {
    throw new Error(`${where}: invalid RFC-3339 timestamp '${text}'`);
  }
  const ms = Date.parse(text);
  if (!Number.isFinite(ms)) {
    throw new Error(`${where}: invalid RFC-3339 timestamp '${text}'`);
  }
  return ms;
}

function checkCiOrder(ciLow: number | null, ciHigh: number | null, where: string): void {
  if (ciLow !== null && ciHigh !== null && ciLow > ciHigh) {
    throw new Error(`${where}.ciLow (${ciLow}) exceeds ciHigh (${ciHigh})`);
  }
}

function validateRelativePosixPath(path: string, where: string): void {
  if (path.startsWith("/") || path.includes("\\")) {
    throw new Error(`${where}: must be a relative POSIX path`);
  }
  if (path.split("/").some((segment) => segment === "" || segment === "." || segment === "..")) {
    throw new Error(`${where}: must not contain empty, '.', or '..' segments`);
  }
}

export function parseReceiptV2(value: JsonValue, context = "receipt"): ReceiptV2 {
  const root = asObject(value, context);
  if (Object.hasOwn(root, "verdict")) {
    throw new Error(`${context}: must not store 'verdict' (computed by scoreboard)`);
  }
  for (const key of REQUIRED_TOP_LEVEL_KEYS) {
    reqField(root, key, context);
  }
  const schema = reqNonEmptyString(root, "schema", context);
  if (schema !== RECEIPT_SCHEMA_V2) {
    throw new Error(`${context}.schema: expected '${RECEIPT_SCHEMA_V2}', got '${schema}'`);
  }
  const gate = reqNonEmptyString(root, "gate", context);
  const runId = reqNonEmptyString(root, "runId", context);
  const engineSha = reqHex(root, "engineSha", SHA1_PATTERN, "40 lowercase hex characters", context);
  const dirty = asBoolean(reqField(root, "dirty", context), `${context}.dirty`);
  if (dirty) {
    throw new Error(`${context}.dirty: must be false (refusing receipt from a dirty tree)`);
  }
  const treeHash = reqHex(root, "treeHash", SHA1_PATTERN, "40 lowercase hex characters", context);
  const binarySha256 = reqHex(
    root,
    "binarySha256",
    SHA256_PATTERN,
    "64 lowercase hex characters",
    context,
  );
  const buildProfile = reqNonEmptyString(root, "buildProfile", context);
  const rustc = optNonEmptyString(root, "rustc", context);
  const rustflags = optString(root, "rustflags", context);
  const argv = reqStringArray(root, "argv", context, true);
  const toolSha = optHex(root, "toolSha", SHA1_PATTERN, "40 lowercase hex characters", context);
  const startedAt = reqNonEmptyString(root, "startedAt", context);
  const endedAt = reqNonEmptyString(root, "endedAt", context);
  if (parseTimestampMs(endedAt, `${context}.endedAt`) < parseTimestampMs(startedAt, `${context}.startedAt`)) {
    throw new Error(`${context}.endedAt must be >= ${context}.startedAt`);
  }

  const hostObj = asObject(reqField(root, "host", context), `${context}.host`);
  const host: ReceiptHost = {
    cpu: optNonEmptyString(hostObj, "cpu", `${context}.host`),
    gpu: optNonEmptyString(hostObj, "gpu", `${context}.host`),
    ramBytes: optInt(hostObj, "ramBytes", `${context}.host`, true),
    os: reqNonEmptyString(hostObj, "os", `${context}.host`),
    kernel: optNonEmptyString(hostObj, "kernel", `${context}.host`),
    governor: optNonEmptyString(hostObj, "governor", `${context}.host`),
    virtualized: optBool(hostObj, "virtualized", `${context}.host`),
  };

  const corpusObj = asObject(reqField(root, "corpus", context), `${context}.corpus`);
  const corpus: ReceiptCorpus = {
    name: reqNonEmptyString(corpusObj, "name", `${context}.corpus`),
    revision: optNonEmptyString(corpusObj, "revision", `${context}.corpus`),
    digest: optHex(corpusObj, "digest", SHA256_PATTERN, "64 lowercase hex characters", `${context}.corpus`),
    patchDigest: optHex(
      corpusObj,
      "patchDigest",
      SHA256_PATTERN,
      "64 lowercase hex characters",
      `${context}.corpus`,
    ),
  };

  const countsObj = asObject(reqField(root, "counts", context), `${context}.counts`);
  const counts: ReceiptCounts = {
    total: reqInt(countsObj, "total", `${context}.counts`),
    executed: reqInt(countsObj, "executed", `${context}.counts`),
    pass: reqInt(countsObj, "pass", `${context}.counts`),
    fail: reqInt(countsObj, "fail", `${context}.counts`),
    error: reqInt(countsObj, "error", `${context}.counts`),
    timeout: reqInt(countsObj, "timeout", `${context}.counts`),
    crash: reqInt(countsObj, "crash", `${context}.counts`),
    skip: reqInt(countsObj, "skip", `${context}.counts`),
    unrun: reqInt(countsObj, "unrun", `${context}.counts`),
    manual: reqInt(countsObj, "manual", `${context}.counts`),
  };
  const executed = counts.pass + counts.fail + counts.error + counts.timeout + counts.crash;
  if (counts.executed !== executed) {
    throw new Error(
      `${context}.counts.executed (${counts.executed}) != pass+fail+error+timeout+crash (${executed})`,
    );
  }
  const total = counts.executed + counts.skip + counts.unrun + counts.manual;
  if (counts.total !== total) {
    throw new Error(
      `${context}.counts.total (${counts.total}) != executed+skip+unrun+manual (${total})`,
    );
  }

  const selObj = asObject(reqField(root, "selection", context), `${context}.selection`);
  const kindRaw = reqNonEmptyString(selObj, "kind", `${context}.selection`);
  if (kindRaw !== "full" && kindRaw !== "subset") {
    throw new Error(`${context}.selection.kind: expected 'full' or 'subset', got '${kindRaw}'`);
  }
  const expression = optNonEmptyString(selObj, "expression", `${context}.selection`);
  const inventoryCount = optInt(selObj, "inventoryCount", `${context}.selection`);
  if (inventoryCount !== null) {
    if (inventoryCount < counts.total) {
      throw new Error(
        `${context}.selection.inventoryCount (${inventoryCount}) < counts.total (${counts.total})`,
      );
    }
    if (kindRaw === "full" && inventoryCount !== counts.total) {
      throw new Error(
        `${context}.selection.inventoryCount (${inventoryCount}) must equal counts.total (${counts.total}) for full selection`,
      );
    }
  }
  const selection: ReceiptSelection = { kind: kindRaw, expression, inventoryCount };

  const tolerance = reqField(root, "tolerance", context);
  const timeoutMs = optInt(root, "timeoutMs", context, true);
  const processModel = reqNonEmptyString(root, "processModel", context);

  const refRaw = reqField(root, "reference", context);
  let reference: ReceiptReference | null = null;
  if (refRaw !== null) {
    const refObj = asObject(refRaw, `${context}.reference`);
    reference = {
      name: reqNonEmptyString(refObj, "name", `${context}.reference`),
      version: optNonEmptyString(refObj, "version", `${context}.reference`),
      sha256: optHex(refObj, "sha256", SHA256_PATTERN, "64 lowercase hex characters", `${context}.reference`),
      flags: reqStringArray(refObj, "flags", `${context}.reference`, false),
    };
  }

  const designRaw = reqField(root, "design", context);
  let design: ReceiptDesign | null = null;
  if (designRaw !== null) {
    const designObj = asObject(designRaw, `${context}.design`);
    const seedRaw = reqField(designObj, "seed", `${context}.design`);
    let seed: string | number | null = null;
    if (seedRaw !== null) {
      const seedTag = tagOf(seedRaw);
      if (seedTag === "[object String]") {
        const text = asString(seedRaw, `${context}.design.seed`);
        if (text.trim().length === 0) throw new Error(`${context}.design.seed: must not be empty`);
        seed = text;
      } else if (seedTag === "[object Number]") {
        seed = reqInt(designObj, "seed", `${context}.design`);
      } else {
        throw new Error(`${context}.design.seed: expected non-empty string, non-negative integer, or null`);
      }
    }
    design = {
      runs: optInt(designObj, "runs", `${context}.design`, true),
      launches: optInt(designObj, "launches", `${context}.design`, true),
      order: optNonEmptyString(designObj, "order", `${context}.design`),
      seed,
    };
  }

  const estimateRaw = reqField(root, "estimate", context);
  let estimate: ReceiptEstimate | null = null;
  if (estimateRaw !== null) {
    const estObj = asObject(estimateRaw, `${context}.estimate`);
    const ciLow = optFiniteNumber(estObj, "ciLow", `${context}.estimate`);
    const ciHigh = optFiniteNumber(estObj, "ciHigh", `${context}.estimate`);
    checkCiOrder(ciLow, ciHigh, `${context}.estimate`);
    estimate = {
      metric: reqNonEmptyString(estObj, "metric", `${context}.estimate`),
      value: optFiniteNumber(estObj, "value", `${context}.estimate`),
      ciLow,
      ciHigh,
      method: optNonEmptyString(estObj, "method", `${context}.estimate`),
    };
  }

  const aaRaw = reqField(root, "aa", context);
  let aa: ReceiptAa | null = null;
  if (aaRaw !== null) {
    const aaObj = asObject(aaRaw, `${context}.aa`);
    const ciLow = optFiniteNumber(aaObj, "ciLow", `${context}.aa`);
    const ciHigh = optFiniteNumber(aaObj, "ciHigh", `${context}.aa`);
    checkCiOrder(ciLow, ciHigh, `${context}.aa`);
    aa = { ciLow, ciHigh };
  }

  const rawObj = asObject(reqField(root, "rawSamples", context), `${context}.rawSamples`);
  const rawPath = reqNonEmptyString(rawObj, "path", `${context}.rawSamples`);
  validateRelativePosixPath(rawPath, `${context}.rawSamples.path`);
  const rawSha = reqHex(rawObj, "sha256", SHA256_PATTERN, "64 lowercase hex characters", `${context}.rawSamples`);

  return {
    schema: RECEIPT_SCHEMA_V2,
    gate,
    runId,
    engineSha,
    dirty: false,
    treeHash,
    binarySha256,
    buildProfile,
    rustc,
    rustflags,
    argv,
    toolSha,
    startedAt,
    endedAt,
    host,
    corpus,
    selection,
    counts,
    tolerance,
    timeoutMs,
    processModel,
    reference,
    design,
    estimate,
    aa,
    rawSamples: { path: rawPath, sha256: rawSha },
  };
}

export function writeReceiptForFile(reportPath: string, options: EmitReceiptOptions): string {
  const git = options.gitState ?? probeGit(options.repoRoot);
  if (git.dirty) {
    throw new Error("refusing to emit aux-engine/receipt/2 from a dirty git tree");
  }
  if (!existsSync(options.binaryPath)) {
    throw new Error(`binary not found for binarySha256: ${options.binaryPath}`);
  }
  if (!existsSync(reportPath)) {
    throw new Error(`raw report file not found: ${reportPath}`);
  }
  const rustflagsRaw = (process.env.RUSTFLAGS ?? "").trim();
  const host = probeHost();
  const receipt: JsonObject = {
    schema: RECEIPT_SCHEMA_V2,
    gate: options.gate,
    runId: `${options.startedAt}-${git.engineSha.slice(0, 8)}`,
    engineSha: git.engineSha,
    dirty: false,
    treeHash: git.treeHash,
    binarySha256: sha256File(options.binaryPath),
    buildProfile: detectBuildProfile(options.binaryPath),
    rustc: commandLine("rustc", ["--version"]),
    rustflags: rustflagsRaw.length > 0 ? rustflagsRaw : null,
    argv: [...options.argv],
    toolSha: git.engineSha,
    startedAt: options.startedAt,
    endedAt: options.endedAt,
    host: {
      cpu: host.cpu,
      gpu: host.gpu,
      ramBytes: host.ramBytes,
      os: host.os,
      kernel: host.kernel,
      governor: host.governor,
      virtualized: host.virtualized,
    },
    corpus: {
      name: options.corpus.name,
      revision: options.corpus.revision,
      digest: options.corpus.digest,
      patchDigest: options.corpus.patchDigest,
    },
    selection: {
      kind: options.selection.kind,
      expression: options.selection.expression,
      inventoryCount: options.selection.inventoryCount,
    },
    counts: {
      total: options.counts.total,
      executed: options.counts.executed,
      pass: options.counts.pass,
      fail: options.counts.fail,
      error: options.counts.error,
      timeout: options.counts.timeout,
      crash: options.counts.crash,
      skip: options.counts.skip,
      unrun: options.counts.unrun,
      manual: options.counts.manual,
    },
    tolerance: options.tolerance ?? null,
    timeoutMs: options.timeoutMs ?? null,
    processModel: options.processModel,
    reference: options.reference
      ? {
          name: options.reference.name,
          version: options.reference.version,
          sha256: options.reference.sha256,
          flags: [...options.reference.flags],
        }
      : null,
    design: options.design
      ? {
          runs: options.design.runs,
          launches: options.design.launches,
          order: options.design.order,
          seed: options.design.seed,
        }
      : null,
    estimate: options.estimate
      ? {
          metric: options.estimate.metric,
          value: options.estimate.value,
          ciLow: options.estimate.ciLow,
          ciHigh: options.estimate.ciHigh,
          method: options.estimate.method,
        }
      : null,
    aa: options.aa
      ? {
          ciLow: options.aa.ciLow,
          ciHigh: options.aa.ciHigh,
        }
      : null,
    rawSamples: {
      path: basename(reportPath),
      sha256: sha256File(reportPath),
    },
  };
  const encoded = `${JSON.stringify(receipt, null, 2)}\n`;
  parseReceiptV2(parseJsonValue(encoded, "receipt"), "receipt");
  const outPath = receiptPathFor(reportPath);
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, encoded, "utf8");
  return outPath;
}
