// Statistical engine for paired, interleaved browser comparisons (ROADMAP §9.1).
//
// Implements deterministic ABBA scheduling, per-page paired log ratios,
// geometric means, two-level cluster bootstrap 95% confidence intervals
// (resampling both page and launch), tie-corrected Mann-Whitney U tests,
// A/A host-fitness checks, and §9.1 item 7 claim classification.

export type MetricDirection = "lower-is-better" | "higher-is-better";
export type EngineSlot = "a" | "b";
export type ClaimWord = "faster" | "slower" | "parity" | "inconclusive";

export interface PairedSample {
  page: string;
  launch: number;
  run: number;
  order: "AB" | "BA";
  valueA: number | null;
  valueB: number | null;
  errorA: string | null;
  errorB: string | null;
}

export interface LaunchSlot {
  launch: number;
  block: number;
  slot: EngineSlot;
  pages: string[];
}

export interface PageComparison {
  page: string;
  pairs: number;
  droppedPairs: number;
  medianA: number | null;
  medianB: number | null;
  geoMeanRatio: number | null;
  meanLogRatio: number | null;
}

export interface BootstrapEstimate {
  ratio: number;
  ciLow: number;
  ciHigh: number;
  resamples: number;
  seed: number;
  method: "cluster-bootstrap-page-launch";
}

export interface MannWhitneyResult {
  u: number;
  z: number;
  pValue: number;
}

export interface AaEvaluation {
  pass: boolean;
  ratio: number;
  ciLow: number;
  ciHigh: number;
  tolerance: number;
  reason: string;
}

export interface ComparisonSummary {
  metric: string;
  direction: MetricDirection;
  parityMargin: number;
  totalPairs: number;
  validPairs: number;
  droppedPairs: number;
  p50A: number | null;
  p75A: number | null;
  p95A: number | null;
  p50B: number | null;
  p75B: number | null;
  p95B: number | null;
  p50Ratio: number | null;
  p75Ratio: number | null;
  p95Ratio: number | null;
  estimate: BootstrapEstimate | null;
  mannWhitney: MannWhitneyResult | null;
  claim: ClaimWord;
  worstPages: PageComparison[];
  pages: PageComparison[];
}

/** Deterministic Mulberry32 PRNG returning floats in `[0, 1)`. */
export function createPrng(seed: number): () => number {
  let state = seed >>> 0;
  return (): number => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function shuffleInPlace<T>(items: T[], rand: () => number): T[] {
  for (let i = items.length - 1; i > 0; i--) {
    const j = Math.floor(rand() * (i + 1));
    const tmp = items[i];
    items[i] = items[j];
    items[j] = tmp;
  }
  return items;
}

/**
 * Generates an interleaved ABBA schedule with randomized page ordering per
 * launch. Guarantees an equal number of `a` and `b` launches when `launches`
 * is even (and at most 1 difference if odd).
 */
export function generateAbbaSchedule(
  launches: number,
  pages: string[],
  seed: number,
): LaunchSlot[] {
  if (!Number.isInteger(launches) || launches < 2) {
    throw new Error(`launches must be an integer >= 2, got ${String(launches)}`);
  }
  if (pages.length === 0) {
    throw new Error("pages must not be empty");
  }
  const rand = createPrng(seed);
  const pattern: EngineSlot[] = ["a", "b", "b", "a"];
  const schedule: LaunchSlot[] = [];
  for (let i = 0; i < launches; i++) {
    const block = Math.floor(i / 4);
    const slot = pattern[i % 4];
    const shuffled = shuffleInPlace([...pages], rand);
    schedule.push({ launch: i, block, slot, pages: shuffled });
  }
  return schedule;
}

export function percentile(sorted: number[], p: number): number | null {
  if (sorted.length === 0) return null;
  const clamped = Math.max(0, Math.min(1, p));
  const idx = (sorted.length - 1) * clamped;
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  const frac = idx - lo;
  return sorted[lo] * (1 - frac) + sorted[hi] * frac;
}

function medianOf(values: number[]): number | null {
  if (values.length === 0) return null;
  const sorted = values.toSorted((x, y) => x - y);
  return percentile(sorted, 0.5);
}

function validPairEntries(samples: PairedSample[]): Array<{
  page: string;
  launch: number;
  valueA: number;
  valueB: number;
  logRatio: number;
  ratio: number;
}> {
  const out: Array<{
    page: string;
    launch: number;
    valueA: number;
    valueB: number;
    logRatio: number;
    ratio: number;
  }> = [];
  for (const s of samples) {
    if (
      s.errorA !== null ||
      s.errorB !== null ||
      s.valueA === null ||
      s.valueB === null ||
      !Number.isFinite(s.valueA) ||
      !Number.isFinite(s.valueB) ||
      s.valueA <= 0 ||
      s.valueB <= 0
    ) {
      continue;
    }
    const ratio = s.valueA / s.valueB;
    out.push({
      page: s.page,
      launch: s.launch,
      valueA: s.valueA,
      valueB: s.valueB,
      logRatio: Math.log(ratio),
      ratio,
    });
  }
  return out;
}

/**
 * Two-level cluster bootstrap 95% confidence interval for the geometric mean
 * ratio (`candidate A / reference B`), resampling both pages and launches with
 * replacement per ROADMAP §9.1 item 6.
 */
export function clusterBootstrapCi(
  samples: PairedSample[],
  resamples = 2000,
  seed = 0x20261222,
): BootstrapEstimate | null {
  const entries = validPairEntries(samples);
  if (entries.length === 0) return null;
  if (resamples < 100) {
    throw new Error(`resamples must be >= 100, got ${String(resamples)}`);
  }

  const pageSet = new Set<string>();
  const launchSet = new Set<number>();
  const cellMap = new Map<string, number[]>();
  let totalLog = 0;

  for (const e of entries) {
    pageSet.add(e.page);
    launchSet.add(e.launch);
    totalLog += e.logRatio;
    const key = `${e.page}\0${String(e.launch)}`;
    const bucket = cellMap.get(key);
    if (bucket) {
      bucket.push(e.logRatio);
    } else {
      cellMap.set(key, [e.logRatio]);
    }
  }

  const observedRatio = Math.exp(totalLog / entries.length);
  const pages = [...pageSet].toSorted();
  const launches = [...launchSet].toSorted((x, y) => x - y);
  const rand = createPrng(seed);
  const bootMeans: number[] = [];

  for (let b = 0; b < resamples; b++) {
    let sum = 0;
    let count = 0;
    for (let pi = 0; pi < pages.length; pi++) {
      const page = pages[Math.floor(rand() * pages.length)];
      for (let li = 0; li < launches.length; li++) {
        const launch = launches[Math.floor(rand() * launches.length)];
        const bucket = cellMap.get(`${page}\0${String(launch)}`);
        if (!bucket) continue;
        for (const lr of bucket) {
          sum += lr;
          count++;
        }
      }
    }
    if (count > 0) {
      bootMeans.push(Math.exp(sum / count));
    }
  }

  if (bootMeans.length === 0) return null;
  bootMeans.sort((x, y) => x - y);
  const ciLow = percentile(bootMeans, 0.025) ?? observedRatio;
  const ciHigh = percentile(bootMeans, 0.975) ?? observedRatio;
  return {
    ratio: observedRatio,
    ciLow,
    ciHigh,
    resamples: bootMeans.length,
    seed,
    method: "cluster-bootstrap-page-launch",
  };
}

// Complementary error function approximation (Abramowitz & Stegun 7.1.26, max err < 1.5e-7).
function erfc(x: number): number {
  const z = Math.abs(x);
  const t = 1 / (1 + 0.5 * z);
  const poly =
    t *
    Math.exp(
      -z * z -
        1.26551223 +
        t *
          (1.00002368 +
            t *
              (0.37409196 +
                t *
                  (0.09678418 +
                    t *
                      (-0.18628806 +
                        t *
                          (0.27886807 +
                            t *
                              (-1.13520398 +
                                t *
                                  (1.48851587 +
                                    t * (-0.82215223 + t * 0.17087277)))))))),
    );
  return x >= 0 ? poly : 2 - poly;
}

/**
 * Two-sided tie-corrected Mann-Whitney U test (normal approximation).
 */
export function mannWhitneyU(valuesA: number[], valuesB: number[]): MannWhitneyResult | null {
  const n1 = valuesA.length;
  const n2 = valuesB.length;
  if (n1 === 0 || n2 === 0) return null;

  const combined: Array<{ v: number; isA: boolean }> = [];
  for (const v of valuesA) {
    if (Number.isFinite(v)) combined.push({ v, isA: true });
  }
  for (const v of valuesB) {
    if (Number.isFinite(v)) combined.push({ v, isA: false });
  }
  const c1 = combined.filter((item) => item.isA).length;
  const c2 = combined.length - c1;
  if (c1 === 0 || c2 === 0) return null;

  combined.sort((x, y) => x.v - y.v);
  let rankSumA = 0;
  let tieCorrection = 0;
  let i = 0;
  while (i < combined.length) {
    let j = i + 1;
    while (j < combined.length && combined[j].v === combined[i].v) {
      j++;
    }
    const tieCount = j - i;
    const avgRank = (i + 1 + j) / 2;
    for (let k = i; k < j; k++) {
      if (combined[k].isA) rankSumA += avgRank;
    }
    if (tieCount > 1) {
      tieCorrection += tieCount ** 3 - tieCount;
    }
    i = j;
  }

  const uA = rankSumA - (c1 * (c1 + 1)) / 2;
  const uB = c1 * c2 - uA;
  const u = Math.min(uA, uB);
  const meanU = (c1 * c2) / 2;
  const total = c1 + c2;
  const denom = total * (total - 1);
  const varianceU =
    denom > 0 ? ((c1 * c2) / 12) * (total + 1 - tieCorrection / denom) : 0;
  if (varianceU <= 0) {
    return { u, z: 0, pValue: 1 };
  }
  const z = (uA - meanU) / Math.sqrt(varianceU);
  const pValue = Math.max(0, Math.min(1, erfc(Math.abs(z) / Math.SQRT2)));
  return { u, z, pValue };
}

/**
 * Classifies a comparison strictly under ROADMAP §9.1 item 7.
 *
 * Ratio is always `candidate A / reference B`:
 * - `lower-is-better` (latency/ms): `< 1.0` is faster, `> 1.0` is slower.
 * - `higher-is-better` (score/fps): `> 1.0` is faster, `< 1.0` is slower.
 */
export function classifyClaim(
  ciLow: number,
  ciHigh: number,
  direction: MetricDirection,
  parityMargin: number,
): ClaimWord {
  const lowBound = 1 - parityMargin;
  const highBound = 1 + parityMargin;
  if (ciLow >= lowBound && ciHigh <= highBound) {
    return "parity";
  }
  if (direction === "lower-is-better") {
    if (ciHigh < 1) return "faster";
    if (ciLow > 1) return "slower";
  } else {
    if (ciLow > 1) return "faster";
    if (ciHigh < 1) return "slower";
  }
  return "inconclusive";
}

/** Checks §9.1 item 5 A/A fitness: 95% CI on ratio must stay within `[1 - tol, 1 + tol]`. */
export function evaluateAaCheck(
  samples: PairedSample[],
  tolerance = 0.02,
  resamples = 2000,
  seed = 0x20261222,
): AaEvaluation | null {
  const estimate = clusterBootstrapCi(samples, resamples, seed);
  if (!estimate) return null;
  const lowBound = 1 - tolerance;
  const highBound = 1 + tolerance;
  const pass = estimate.ciLow >= lowBound && estimate.ciHigh <= highBound;
  return {
    pass,
    ratio: estimate.ratio,
    ciLow: estimate.ciLow,
    ciHigh: estimate.ciHigh,
    tolerance,
    reason: pass
      ? `95% CI [${estimate.ciLow.toFixed(4)}, ${estimate.ciHigh.toFixed(4)}] within [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}]`
      : `95% CI [${estimate.ciLow.toFixed(4)}, ${estimate.ciHigh.toFixed(4)}] exceeds [${lowBound.toFixed(3)}, ${highBound.toFixed(3)}]`,
  };
}

export function summarizeComparison(
  samples: PairedSample[],
  metric: string,
  direction: MetricDirection,
  parityMargin: number,
  resamples = 2000,
  seed = 0x20261222,
): ComparisonSummary {
  const valid = validPairEntries(samples);
  const byPage = new Map<
    string,
    { total: number; a: number[]; b: number[]; logs: number[] }
  >();
  for (const s of samples) {
    let entry = byPage.get(s.page);
    if (!entry) {
      entry = { total: 0, a: [], b: [], logs: [] };
      byPage.set(s.page, entry);
    }
    entry.total++;
  }
  for (const v of valid) {
    const entry = byPage.get(v.page);
    if (entry) {
      entry.a.push(v.valueA);
      entry.b.push(v.valueB);
      entry.logs.push(v.logRatio);
    }
  }

  const pages: PageComparison[] = [];
  for (const [page, entry] of [...byPage.entries()].toSorted((x, y) =>
    x[0].localeCompare(y[0]),
  )) {
    const meanLog =
      entry.logs.length > 0
        ? entry.logs.reduce((acc, x) => acc + x, 0) / entry.logs.length
        : null;
    pages.push({
      page,
      pairs: entry.logs.length,
      droppedPairs: entry.total - entry.logs.length,
      medianA: medianOf(entry.a),
      medianB: medianOf(entry.b),
      geoMeanRatio: meanLog === null ? null : Math.exp(meanLog),
      meanLogRatio: meanLog,
    });
  }

  const worstPages = [...pages]
    .filter((p) => p.geoMeanRatio !== null)
    .toSorted((x, y) => {
      const rx = x.geoMeanRatio ?? 1;
      const ry = y.geoMeanRatio ?? 1;
      return direction === "lower-is-better" ? ry - rx : rx - ry;
    })
    .slice(0, 10);

  const valsA = valid.map((v) => v.valueA).toSorted((x, y) => x - y);
  const valsB = valid.map((v) => v.valueB).toSorted((x, y) => x - y);
  const ratios = valid.map((v) => v.ratio).toSorted((x, y) => x - y);
  const estimate = clusterBootstrapCi(samples, resamples, seed);
  const mannWhitney = mannWhitneyU(valsA, valsB);
  const claim: ClaimWord = estimate
    ? classifyClaim(estimate.ciLow, estimate.ciHigh, direction, parityMargin)
    : "inconclusive";

  return {
    metric,
    direction,
    parityMargin,
    totalPairs: samples.length,
    validPairs: valid.length,
    droppedPairs: samples.length - valid.length,
    p50A: percentile(valsA, 0.5),
    p75A: percentile(valsA, 0.75),
    p95A: percentile(valsA, 0.95),
    p50B: percentile(valsB, 0.5),
    p75B: percentile(valsB, 0.75),
    p95B: percentile(valsB, 0.95),
    p50Ratio: percentile(ratios, 0.5),
    p75Ratio: percentile(ratios, 0.75),
    p95Ratio: percentile(ratios, 0.95),
    estimate,
    mannWhitney,
    claim,
    worstPages,
    pages,
  };
}
