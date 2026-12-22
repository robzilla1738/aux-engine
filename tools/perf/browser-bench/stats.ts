// Pin parsing, deterministic tree hashing, and A/A interval statistics for
// browser benchmark suites (Speedometer 3.x, JetStream 3.x, MotionMark 1.3.x).

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";

export type SuiteName = "speedometer" | "jetstream" | "motionmark";

export interface BenchPin {
  name: SuiteName;
  suite: string;
  url: string;
  revision: string;
  digest: string;
  entry: string;
  purpose: string;
}

export interface SuiteStats {
  count: number;
  mean: number;
  median: number;
  min: number;
  max: number;
  stdev: number;
}

export interface AaCheckResult {
  pass: boolean;
  ratio: number;
  ciLow: number;
  ciHigh: number;
  tolerance: number;
  reason: string;
}

function parseSuiteName(name: string): SuiteName | null {
  switch (name) {
    case "speedometer":
    case "jetstream":
    case "motionmark":
      return name;
    default:
      return null;
  }
}

export function parseBenchPins(source: string): BenchPin[] {
  const pins: BenchPin[] = [];
  let current: Map<string, string> | null = null;

  const flush = (): void => {
    if (!current) return;
    const rawName = current.get("name") ?? "";
    const name = parseSuiteName(rawName);
    const suite = current.get("suite") ?? rawName;
    const url = current.get("url") ?? "";
    const revision = current.get("revision") ?? "";
    const digest = current.get("digest") ?? "";
    const entry = current.get("entry") ?? "";
    const purpose = current.get("purpose") ?? "";
    if (name === null) {
      throw new Error(`unknown benchmark suite '${rawName}'`);
    }
    if (url.length === 0 || entry.length === 0) {
      throw new Error(`bench pin '${name}' missing url or entry`);
    }
    if (!/^[0-9a-f]{40}$/.test(revision)) {
      throw new Error(`bench pin '${name}' has non-pinned revision '${revision}' (expected 40-hex commit SHA)`);
    }
    if (!/^[0-9a-f]{64}$/.test(digest)) {
      throw new Error(`bench pin '${name}' has invalid digest '${digest}' (expected 64-hex SHA-256)`);
    }
    pins.push({ name, suite, url, revision, digest, entry, purpose });
    current = null;
  };

  for (const rawLine of source.split("\n")) {
    const line = rawLine.trim();
    if (line.length === 0 || line.startsWith("#")) continue;
    const tableMatch = /^\[([a-z0-9-]+)\.([a-z0-9-]+)\]$/.exec(line);
    if (tableMatch) {
      flush();
      if (tableMatch[1] === "bench") {
        current = new Map([["name", tableMatch[2]]]);
      }
      continue;
    }
    if (!current) continue;
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const key = line.slice(0, eq).trim();
    const value = line.slice(eq + 1).trim().replace(/^"|"$/g, "");
    current.set(key, value);
  }
  flush();
  return pins;
}

export function computeTreeDigest(repoDir: string): string {
  const raw = execFileSync("git", ["-C", repoDir, "ls-files", "-z"], {
    encoding: "buffer",
    maxBuffer: 64 * 1024 * 1024,
    timeout: 60_000,
  });
  const files = raw
    .toString("utf8")
    .split("\0")
    .filter((entry) => entry.length > 0)
    .toSorted();
  const hasher = createHash("sha256");
  for (const rel of files) {
    const fileDigest = createHash("sha256").update(readFileSync(join(repoDir, rel))).digest("hex");
    hasher.update(`${rel}\0${fileDigest}\n`);
  }
  return hasher.digest("hex");
}

function assertPositiveFinite(values: number[], label: string): void {
  if (values.length === 0) throw new Error(`${label} must not be empty`);
  for (const value of values) {
    if (!Number.isFinite(value) || value <= 0) {
      throw new Error(`${label} contains non-positive or non-finite value: ${String(value)}`);
    }
  }
}

export function computeSuiteStats(values: number[]): SuiteStats {
  assertPositiveFinite(values, "scores");
  const sorted = values.toSorted((a, b) => a - b);
  const sum = values.reduce((acc, v) => acc + v, 0);
  const mean = sum / values.length;
  const mid = Math.floor(sorted.length / 2);
  const median = sorted.length % 2 === 0 ? (sorted[mid - 1] + sorted[mid]) / 2 : sorted[mid];
  const variance =
    values.length > 1
      ? values.reduce((acc, v) => acc + (v - mean) ** 2, 0) / (values.length - 1)
      : 0;
  return {
    count: values.length,
    mean,
    median,
    min: sorted[0],
    max: sorted[sorted.length - 1],
    stdev: Math.sqrt(variance),
  };
}

// Student's t 97.5% two-sided critical values for df = 1..30; normal 1.96 above 30.
function tCritical95(df: number): number {
  const table = [
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228,
    2.201, 2.179, 2.16, 2.145, 2.131, 2.12, 2.11, 2.101, 2.093, 2.086,
    2.08, 2.074, 2.069, 2.064, 2.06, 2.056, 2.052, 2.048, 2.045, 2.042,
  ];
  if (df <= 0) return Number.POSITIVE_INFINITY;
  if (df <= table.length) return table[df - 1];
  return 1.96;
}

/**
 * Checks an A/A run against a symmetric multiplicative band `[1 - tolerance, 1 + tolerance]`.
 *
 * Uses the paired log-ratio geometric mean and two-sided 95% t-interval when
 * `samplesA.length >= 2`. For a single A/A pair (`n === 1`), no interval can be
 * estimated, so the raw ratio itself is checked and the interval stays `[ratio, ratio]`
 * only if the caller explicitly accepts `n === 1`? Better: report `reason` explicitly
 * and mark single-pair runs as requiring `n >= 2` unless exact spread is inside tolerance
 * with explicit `singlePair` note.
 */
export function checkAaBand(
  samplesA: number[],
  samplesB: number[],
  tolerance = 0.02,
): AaCheckResult {
  if (!Number.isFinite(tolerance) || tolerance <= 0 || tolerance >= 1) {
    throw new Error(`invalid A/A tolerance: ${String(tolerance)}`);
  }
  assertPositiveFinite(samplesA, "samplesA");
  assertPositiveFinite(samplesB, "samplesB");
  if (samplesA.length !== samplesB.length) {
    throw new Error(`mismatched A/A pair counts: ${samplesA.length} vs ${samplesB.length}`);
  }
  const n = samplesA.length;
  const logRatios = samplesA.map((a, i) => Math.log(a / samplesB[i]));
  const meanLog = logRatios.reduce((acc, v) => acc + v, 0) / n;
  const ratio = Math.exp(meanLog);
  if (n === 1) {
    const lowBound = 1 - tolerance;
    const highBound = 1 + tolerance;
    const inBand = ratio >= lowBound && ratio <= highBound;
    return {
      pass: inBand,
      ratio,
      ciLow: ratio,
      ciHigh: ratio,
      tolerance,
      reason: inBand
        ? `single pair ratio ${ratio.toFixed(4)} within [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}] (interval unestimated for n=1)`
        : `single pair ratio ${ratio.toFixed(4)} outside [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}]`,
    };
  }
  const variance = logRatios.reduce((acc, v) => acc + (v - meanLog) ** 2, 0) / (n - 1);
  const se = Math.sqrt(variance / n);
  const margin = tCritical95(n - 1) * se;
  const ciLow = Math.exp(meanLog - margin);
  const ciHigh = Math.exp(meanLog + margin);
  const lowBound = 1 - tolerance;
  const highBound = 1 + tolerance;
  const pass = ciLow >= lowBound && ciHigh <= highBound;
  return {
    pass,
    ratio,
    ciLow,
    ciHigh,
    tolerance,
    reason: pass
      ? `95% CI [${ciLow.toFixed(4)}, ${ciHigh.toFixed(4)}] within [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}]`
      : `95% CI [${ciLow.toFixed(4)}, ${ciHigh.toFixed(4)}] exceeds [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}]`,
  };
}
