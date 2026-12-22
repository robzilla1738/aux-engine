// Native macOS window (`ae-shell window --script`) pinned-journey runner (v3-strict).
// Translates pinned entries from evidence/compat-lab/journeys-100.json into genuine
// `ae-shell window --script` directives and emits `aux-engine/native-journey-report@2`
// JSON with dual scoring (`v1-native-legacy` vs `v3-strict`) on identical inputs.

import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { inflateSync } from "node:zlib";

import {
  makeCorpus,
  makeCounts,
  makeSelection,
  nowRfc3339Utc,
  probeGit,
  sha256File,
  writeReceiptForFile,
} from "../evidence/receipt.ts";
import { detectChallengeUrl } from "./cdp-oracle.ts";
import { loadJourneyManifest, type PinnedJourneySpec } from "./journey-lab.ts";
import { asObject, parseJsonValue } from "./json-schema.ts";
import {
  computeNativeHeadlessOverlap,
  loadNativeJourneyReport,
  NATIVE_JOURNEY_REPORT_SCHEMA_V3,
  NATIVE_SCORING_LEGACY,
  NATIVE_SCORING_STRICT,
  parseNativeJourneyReport,
  summarizeNativeJourneyDual,
  type NativeBinaryIdentity,
  type NativeJourneyEntry,
  type NativeJourneyReport,
  type NativeJourneyStatus,
  type NativeStrictVerification,
} from "./native-report.ts";

const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const MIN_CAPTURE_WIDTH = 320;
const MIN_CAPTURE_HEIGHT = 240;
const MIN_UNIQUE_COLORS = 4;
const MIN_NON_DOMINANT_RATIO = 0.005;
const NATIVE_CHROME_HEIGHT_PT = 78;

export interface BatchSlice {
  offset: number;
  limit: number;
}

export function parseBatchSpec(raw: string): BatchSlice {
  const parts = raw.split(":");
  if (parts.length !== 2) {
    throw new Error(`--batch expects <offset:limit>, got '${raw}'`);
  }
  const offset = Number.parseInt(parts[0], 10);
  const limit = Number.parseInt(parts[1], 10);
  if (
    !Number.isInteger(offset) ||
    !Number.isInteger(limit) ||
    offset < 0 ||
    limit <= 0 ||
    String(offset) !== parts[0].trim() ||
    String(limit) !== parts[1].trim()
  ) {
    throw new Error(`--batch expects non-negative offset and positive limit, got '${raw}'`);
  }
  return { offset, limit };
}

export function selectJourneysForRun(
  allJourneys: PinnedJourneySpec[],
  priorityOnly: boolean,
  siteFilter: Set<string> | null,
  batch: BatchSlice | null,
): PinnedJourneySpec[] {
  let selected = allJourneys;
  if (priorityOnly) {
    selected = selected.filter((j) => j.priority);
  }
  if (siteFilter) {
    selected = selected.filter((j) => siteFilter.has(j.id) || siteFilter.has(j.initialUrl));
  }
  if (batch) {
    selected = selected.slice(batch.offset, batch.offset + batch.limit);
  }
  return selected;
}

export function mergeResumedJourneys(
  orderedSpecs: PinnedJourneySpec[],
  completedById: Map<string, NativeJourneyEntry>,
): NativeJourneyEntry[] {
  const merged: NativeJourneyEntry[] = [];
  for (const spec of orderedSpecs) {
    const existing = completedById.get(spec.id);
    if (existing) merged.push(existing);
  }
  return merged;
}

export interface ExpectedJourneyStep {
  label: string;
  matchMode: "exact" | "prefix";
  token: string;
}

export interface NativeScriptTranslation {
  scriptText: string;
  beforeScreenshotPath: string;
  afterScreenshotPath: string;
  expectsNavigation: boolean;
  expectedSteps: ExpectedJourneyStep[];
}

export interface ParsedNativeReceipt {
  eventsHandled: number;
  clicks: number;
  keys: number;
  navigations: number;
  navigationsStopped: number;
  navigationFailure: string;
  scriptsExecuted: number;
  scriptErrors: number;
  backingScale: number;
  framesPresented: number;
  closeReason: string;
  typedRefused: number;
  journeySteps: number;
  journeyLog: string;
  finalUrl: string;
  visibleWords: number;
  scrollY: number;
  crashed: boolean;
  errorPage: boolean;
}

export interface DecodedPngInspection {
  valid: boolean;
  stale: boolean;
  reason: string;
  width: number;
  height: number;
  fileBytes: number;
  mtimeMs: number;
  uniqueColors: number;
  nonDominantRatio: number;
  contentHash: string;
  rgb: Uint8Array | null;
}

export interface PngDiffResult {
  distinct: boolean;
  reason: string;
  changedPixels: number;
  totalPixels: number;
  pixelDiffRatio: number;
}

function parseIntField(map: Map<string, string>, key: string): number {
  const raw = map.get(key);
  if (!raw) return 0;
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) ? parsed : 0;
}

function parseFloatField(map: Map<string, string>, key: string, fallback: number): number {
  const raw = map.get(key);
  if (!raw) return fallback;
  const parsed = Number.parseFloat(raw);
  return Number.isFinite(parsed) ? parsed : fallback;
}

export function parseNativeReceipt(stdout: string): ParsedNativeReceipt {
  const fields = new Map<string, string>();
  for (const rawLine of stdout.split("\n")) {
    const idx = rawLine.indexOf("=");
    if (idx <= 0) continue;
    const key = rawLine.slice(0, idx).trim();
    const val = rawLine.slice(idx + 1).trim();
    fields.set(key, val);
  }
  return {
    eventsHandled: parseIntField(fields, "events_handled"),
    clicks: parseIntField(fields, "clicks"),
    keys: parseIntField(fields, "keys"),
    navigations: parseIntField(fields, "navigations"),
    navigationsStopped: parseIntField(fields, "navigations_stopped"),
    navigationFailure: fields.get("navigation_failure") ?? "",
    scriptsExecuted: parseIntField(fields, "scripts_executed"),
    scriptErrors: parseIntField(fields, "script_errors"),
    backingScale: parseFloatField(fields, "backing_scale", 1),
    framesPresented: parseIntField(fields, "frames_presented"),
    closeReason: fields.get("close_reason") ?? "",
    typedRefused: parseIntField(fields, "typed_refused"),
    journeySteps: parseIntField(fields, "journey_steps"),
    journeyLog: fields.get("journey_log") ?? "",
    finalUrl: fields.get("final_url") ?? "",
    visibleWords: parseIntField(fields, "visible_words"),
    scrollY: parseIntField(fields, "scroll_y"),
    crashed: fields.get("crashed") === "true",
    errorPage: fields.get("error_page") === "true",
  };
}

function paethPredictor(a: number, b: number, c: number): number {
  const p = a + b - c;
  const pa = Math.abs(p - a);
  const pb = Math.abs(p - b);
  const pc = Math.abs(p - c);
  if (pa <= pb && pa <= pc) return a;
  if (pb <= pc) return b;
  return c;
}

function bytesPerPixelForColorType(colorType: number): number {
  if (colorType === 0 || colorType === 3) return 1;
  if (colorType === 2) return 3;
  if (colorType === 4) return 2;
  if (colorType === 6) return 4;
  return 0;
}

function invalidPng(
  reason: string,
  fileBytes: number,
  mtimeMs: number,
  stale = false,
): DecodedPngInspection {
  return {
    valid: false,
    stale,
    reason,
    width: 0,
    height: 0,
    fileBytes,
    mtimeMs,
    uniqueColors: 0,
    nonDominantRatio: 0,
    contentHash: "",
    rgb: null,
  };
}

// Pure-Node PNG decoder that validates signature, IHDR dimensions, IDAT decompression,
// scanline unfiltering, staleness timestamp, and non-blank visual diversity.
export function inspectPngCapture(
  path: string,
  minWidth = MIN_CAPTURE_WIDTH,
  minHeight = MIN_CAPTURE_HEIGHT,
  minTimestampMs?: number,
): DecodedPngInspection {
  if (!existsSync(path)) return invalidPng("missing-file", 0, 0);
  const st = statSync(path);
  if (minTimestampMs !== undefined && st.mtimeMs < minTimestampMs) {
    return invalidPng("stale-capture-mtime", st.size, st.mtimeMs, true);
  }
  if (st.size < 33) {
    return invalidPng("truncated-png", st.size, st.mtimeMs);
  }

  const raw = readFileSync(path);
  if (!raw.subarray(0, 8).equals(PNG_SIGNATURE)) {
    return invalidPng("invalid-png-signature", st.size, st.mtimeMs);
  }

  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = -1;
  let interlace = 0;
  let hasIhdr = false;
  let hasIend = false;
  let palette: Buffer | null = null;
  const idatChunks: Buffer[] = [];

  let offset = 8;
  while (offset + 12 <= raw.length) {
    const chunkLen = raw.readUInt32BE(offset);
    const chunkType = raw.subarray(offset + 4, offset + 8).toString("ascii");
    const dataStart = offset + 8;
    const dataEnd = dataStart + chunkLen;
    if (dataEnd + 4 > raw.length) {
      return invalidPng("truncated-png-chunk", st.size, st.mtimeMs);
    }
    if (chunkType === "IHDR") {
      if (chunkLen !== 13) return invalidPng("invalid-ihdr-length", st.size, st.mtimeMs);
      width = raw.readUInt32BE(dataStart);
      height = raw.readUInt32BE(dataStart + 4);
      bitDepth = raw[dataStart + 8];
      colorType = raw[dataStart + 9];
      interlace = raw[dataStart + 12];
      hasIhdr = true;
    } else if (chunkType === "PLTE") {
      palette = raw.subarray(dataStart, dataEnd);
    } else if (chunkType === "IDAT") {
      idatChunks.push(raw.subarray(dataStart, dataEnd));
    } else if (chunkType === "IEND") {
      hasIend = true;
      break;
    }
    offset = dataEnd + 4;
  }

  if (!hasIhdr || !hasIend || idatChunks.length === 0) {
    return invalidPng("incomplete-png-chunks", st.size, st.mtimeMs);
  }
  if (width < minWidth || height < minHeight) {
    return invalidPng(`dimensions-too-small:${width}x${height}`, st.size, st.mtimeMs);
  }
  if (bitDepth !== 8 || interlace !== 0) {
    return invalidPng(`unsupported-png-format:depth=${bitDepth},interlace=${interlace}`, st.size, st.mtimeMs);
  }
  const bpp = bytesPerPixelForColorType(colorType);
  if (bpp === 0 || (colorType === 3 && palette === null)) {
    return invalidPng(`unsupported-color-type:${colorType}`, st.size, st.mtimeMs);
  }

  let inflated: Buffer;
  try {
    inflated = inflateSync(Buffer.concat(idatChunks));
  } catch {
    return invalidPng("corrupt-idat-zlib", st.size, st.mtimeMs);
  }

  const stride = width * bpp;
  const expectedLen = height * (1 + stride);
  if (inflated.length !== expectedLen) {
    return invalidPng("idat-length-mismatch", st.size, st.mtimeMs);
  }

  const prevRow = new Uint8Array(stride);
  const currRow = new Uint8Array(stride);
  const rgb = new Uint8Array(width * height * 3);

  for (let y = 0; y < height; y++) {
    const rowStart = y * (1 + stride);
    const filter = inflated[rowStart];
    for (let x = 0; x < stride; x++) {
      const byte = inflated[rowStart + 1 + x];
      const left = x >= bpp ? currRow[x - bpp] : 0;
      const up = prevRow[x];
      const upLeft = x >= bpp ? prevRow[x - bpp] : 0;
      let val = byte;
      if (filter === 1) {
        val = (byte + left) & 0xff;
      } else if (filter === 2) {
        val = (byte + up) & 0xff;
      } else if (filter === 3) {
        val = (byte + ((left + up) >> 1)) & 0xff;
      } else if (filter === 4) {
        val = (byte + paethPredictor(left, up, upLeft)) & 0xff;
      } else if (filter !== 0) {
        return invalidPng(`invalid-png-filter:${filter}`, st.size, st.mtimeMs);
      }
      currRow[x] = val;
    }

    const rowRgbBase = y * width * 3;
    for (let px = 0; px < width; px++) {
      const src = px * bpp;
      const dst = rowRgbBase + px * 3;
      if (colorType === 2 || colorType === 6) {
        rgb[dst] = currRow[src];
        rgb[dst + 1] = currRow[src + 1];
        rgb[dst + 2] = currRow[src + 2];
      } else if (colorType === 0 || colorType === 4) {
        const g = currRow[src];
        rgb[dst] = g;
        rgb[dst + 1] = g;
        rgb[dst + 2] = g;
      } else if (palette !== null) {
        const palIdx = currRow[src] * 3;
        rgb[dst] = palIdx + 2 < palette.length ? palette[palIdx] : 0;
        rgb[dst + 1] = palIdx + 2 < palette.length ? palette[palIdx + 1] : 0;
        rgb[dst + 2] = palIdx + 2 < palette.length ? palette[palIdx + 2] : 0;
      }
    }
    prevRow.set(currRow);
  }

  const totalPixels = width * height;
  const sampleStep = Math.max(1, Math.floor(totalPixels / 25_000));
  const colorCounts = new Map<number, number>();
  let sampledCount = 0;
  let maxColorCount = 0;

  for (let p = 0; p < totalPixels; p += sampleStep) {
    const idx = p * 3;
    const key = ((rgb[idx] >> 4) << 8) | ((rgb[idx + 1] >> 4) << 4) | (rgb[idx + 2] >> 4);
    const nextCount = (colorCounts.get(key) ?? 0) + 1;
    colorCounts.set(key, nextCount);
    if (nextCount > maxColorCount) maxColorCount = nextCount;
    sampledCount++;
  }

  const uniqueColors = colorCounts.size;
  const nonDominantRatio =
    sampledCount === 0 ? 0 : Math.round((1 - maxColorCount / sampledCount) * 10_000) / 10_000;
  const contentHash = createHash("sha256").update(rgb).digest("hex");

  if (uniqueColors < MIN_UNIQUE_COLORS || nonDominantRatio < MIN_NON_DOMINANT_RATIO) {
    return {
      valid: false,
      stale: false,
      reason: `blank-or-monochrome-capture:colors=${uniqueColors},nonDom=${nonDominantRatio}`,
      width,
      height,
      fileBytes: st.size,
      mtimeMs: st.mtimeMs,
      uniqueColors,
      nonDominantRatio,
      contentHash,
      rgb,
    };
  }

  return {
    valid: true,
    stale: false,
    reason: "ok",
    width,
    height,
    fileBytes: st.size,
    mtimeMs: st.mtimeMs,
    uniqueColors,
    nonDominantRatio,
    contentHash,
    rgb,
  };
}

export function comparePngCaptures(
  before: DecodedPngInspection,
  after: DecodedPngInspection,
  minChangedPixels: number,
  skipTopRows = 0,
): PngDiffResult {
  if (!before.valid || !after.valid || before.rgb === null || after.rgb === null) {
    return {
      distinct: false,
      reason: "invalid-capture-pair",
      changedPixels: 0,
      totalPixels: 0,
      pixelDiffRatio: 0,
    };
  }
  if (before.width !== after.width || before.height !== after.height) {
    const totalPixels = after.width * after.height;
    return {
      distinct: true,
      reason: "dimensions-changed",
      changedPixels: totalPixels,
      totalPixels,
      pixelDiffRatio: 1,
    };
  }
  const startRow = Math.max(0, Math.min(before.height - 1, Math.floor(skipTopRows)));
  const startByte = startRow * before.width * 3;
  const comparedPixels = (before.height - startRow) * before.width;
  if (before.contentHash === after.contentHash) {
    return {
      distinct: false,
      reason: "identical-capture-hash",
      changedPixels: 0,
      totalPixels: comparedPixels,
      pixelDiffRatio: 0,
    };
  }

  let changedPixels = 0;
  const beforeRgb = before.rgb;
  const afterRgb = after.rgb;
  for (let i = startByte; i < beforeRgb.length; i += 3) {
    const delta =
      Math.abs(beforeRgb[i] - afterRgb[i]) +
      Math.abs(beforeRgb[i + 1] - afterRgb[i + 1]) +
      Math.abs(beforeRgb[i + 2] - afterRgb[i + 2]);
    if (delta >= 18) changedPixels++;
  }

  const pixelDiffRatio =
    comparedPixels === 0 ? 0 : Math.round((changedPixels / comparedPixels) * 100_000) / 100_000;
  const distinct = changedPixels >= minChangedPixels;
  return {
    distinct,
    reason: distinct ? "ok" : `insufficient-viewport-change:${changedPixels}px`,
    changedPixels,
    totalPixels: comparedPixels,
    pixelDiffRatio,
  };
}

export function translatePinnedJourneyToNativeScript(
  spec: PinnedJourneySpec,
  beforeScreenshotPath: string,
  afterScreenshotPath: string,
): NativeScriptTranslation {
  const csvOrigins = spec.allowedOrigins.join(", ");
  const navWaitMs = Math.min(45_000, Math.max(15_000, spec.timeoutMs));
  const lines: string[] = [
    "click_omnibox",
    `type ${spec.initialUrl}`,
    "key Enter",
    `wait_idle ${navWaitMs}`,
    "assert_no_error_page",
    `assert_origin_allowed ${csvOrigins}`,
    `assert_visible_words_gte ${spec.precondition.minVisibleWords}`,
    "save_url",
    `screenshot ${beforeScreenshotPath}`,
  ];
  const expectedSteps: ExpectedJourneyStep[] = [
    { label: "click_omnibox", matchMode: "exact", token: "click_omnibox" },
    { label: "type_url", matchMode: "prefix", token: "type:" },
    { label: "press_enter", matchMode: "prefix", token: "key:" },
    { label: "wait_initial_idle", matchMode: "exact", token: "wait_idle:ok" },
    { label: "initial_no_error_page", matchMode: "exact", token: "assert_no_error_page:ok" },
    { label: "initial_origin_allowed", matchMode: "prefix", token: "assert_origin_allowed:" },
    { label: "initial_visible_words", matchMode: "prefix", token: "assert_visible_words:" },
    { label: "save_url", matchMode: "prefix", token: "save_url:" },
    { label: "screenshot_before", matchMode: "prefix", token: "screenshot:" },
  ];

  let expectsNavigation = false;

  if (spec.input.kind === "navigate-same-origin-link") {
    expectsNavigation = true;
    const minDestWords = spec.postcondition.minDestinationWords ?? 10;
    lines.push(
      `click_same_origin_link ${csvOrigins}`,
      `wait_idle ${navWaitMs}`,
      "assert_no_error_page",
      "assert_url_changed",
      `assert_origin_allowed ${csvOrigins}`,
      `assert_visible_words_gte ${minDestWords}`,
      `screenshot ${afterScreenshotPath}`,
      "click_back",
      "wait_ms 300",
      "assert_no_error_page",
      `assert_origin_allowed ${csvOrigins}`,
    );
    expectedSteps.push(
      { label: "click_same_origin_link", matchMode: "prefix", token: "click_same_origin_link:" },
      { label: "wait_nav_idle", matchMode: "exact", token: "wait_idle:ok" },
      { label: "dest_no_error_page", matchMode: "exact", token: "assert_no_error_page:ok" },
      { label: "dest_url_changed", matchMode: "prefix", token: "assert_url_changed:" },
      { label: "dest_origin_allowed", matchMode: "prefix", token: "assert_origin_allowed:" },
      { label: "dest_visible_words", matchMode: "prefix", token: "assert_visible_words:" },
      { label: "screenshot_after", matchMode: "prefix", token: "screenshot:" },
      { label: "click_back", matchMode: "exact", token: "click_back" },
      { label: "wait_after_back", matchMode: "exact", token: "wait_ms:300" },
      { label: "back_no_error_page", matchMode: "exact", token: "assert_no_error_page:ok" },
      { label: "back_origin_allowed", matchMode: "prefix", token: "assert_origin_allowed:" },
    );
  } else if (spec.input.kind === "text-input") {
    const query = spec.input.textValue ?? "aux engine";
    const expected = spec.postcondition.expectedTextFragment ?? query;
    lines.push(
      "focus_text_input",
      `type ${query}`,
      "wait_ms 250",
      "assert_no_error_page",
      `assert_focused_value_contains ${expected}`,
      `assert_origin_allowed ${csvOrigins}`,
      `screenshot ${afterScreenshotPath}`,
    );
    expectedSteps.push(
      { label: "focus_text_input", matchMode: "prefix", token: "focus_text_input:" },
      { label: "type_query", matchMode: "prefix", token: "type:" },
      { label: "wait_after_type", matchMode: "exact", token: "wait_ms:250" },
      { label: "input_no_error_page", matchMode: "exact", token: "assert_no_error_page:ok" },
      { label: "assert_focused_value", matchMode: "prefix", token: "assert_focused_value:" },
      { label: "input_origin_allowed", matchMode: "prefix", token: "assert_origin_allowed:" },
      { label: "screenshot_after", matchMode: "prefix", token: "screenshot:" },
    );
  } else {
    const scrollPx = spec.input.scrollDeltaY ?? 360;
    const minScroll = spec.postcondition.minScrollDeltaPx ?? 80;
    lines.push(
      `scroll_down ${scrollPx}`,
      "wait_ms 300",
      "key Tab",
      "wait_ms 150",
      "assert_no_error_page",
      `assert_scroll_or_focus_changed ${minScroll}`,
      `assert_origin_allowed ${csvOrigins}`,
      `screenshot ${afterScreenshotPath}`,
    );
    expectedSteps.push(
      { label: "scroll_down", matchMode: "prefix", token: "scroll_down:" },
      { label: "wait_after_scroll", matchMode: "exact", token: "wait_ms:300" },
      { label: "key_tab", matchMode: "prefix", token: "key:" },
      { label: "wait_after_tab", matchMode: "exact", token: "wait_ms:150" },
      { label: "scroll_no_error_page", matchMode: "exact", token: "assert_no_error_page:ok" },
      { label: "assert_scroll_or_focus", matchMode: "prefix", token: "assert_scroll_or_focus:" },
      { label: "scroll_origin_allowed", matchMode: "prefix", token: "assert_origin_allowed:" },
      { label: "screenshot_after", matchMode: "prefix", token: "screenshot:" },
    );
  }

  lines.push("close");
  expectedSteps.push({ label: "close", matchMode: "exact", token: "close" });

  return {
    scriptText: `${lines.join("\n")}\n`,
    beforeScreenshotPath,
    afterScreenshotPath,
    expectsNavigation,
    expectedSteps,
  };
}

export interface NativeJourneyClassification {
  status: NativeJourneyStatus;
  renderOk: boolean;
  navigationOk: boolean;
  inputOk: boolean;
  detail: string;
}

// Preserved verbatim (`v1-native-legacy`) so new strict runs report BOTH legacy and strict
// results on identical inputs, separating harness corrections from engine changes.
export function classifyNativeJourneyOutcome(
  exitCode: number | null,
  signal: string | null,
  timedOut: boolean,
  receipt: ParsedNativeReceipt,
  stderr: string,
  screenshotsValid: boolean,
  expectsNavigation: boolean,
): NativeJourneyClassification {
  const urlChallenge = receipt.finalUrl ? detectChallengeUrl(receipt.finalUrl) : "";
  const combined =
    `${receipt.navigationFailure} ${stderr} ${receipt.journeyLog} ${receipt.finalUrl}`.toLowerCase();
  const externalGate =
    urlChallenge !== "" ||
    combined.includes("http 403") ||
    combined.includes("http 429") ||
    combined.includes("http 401") ||
    combined.includes("cloudflare") ||
    combined.includes("js_challenge") ||
    combined.includes("err_cert") ||
    combined.includes("certificate");

  const crashed = (signal !== null && !timedOut) || receipt.crashed;
  const renderOk =
    !crashed && !timedOut && !receipt.errorPage && receipt.journeyLog.includes("assert_no_error_page:ok");
  const navigationOk = expectsNavigation
    ? exitCode === 0 && receipt.navigations >= 2
    : renderOk && receipt.navigations >= 1;
  const inputOk = !crashed && !timedOut && receipt.eventsHandled > 0 && receipt.journeySteps > 0;

  if (externalGate && (exitCode !== 0 || urlChallenge !== "")) {
    return {
      status: "blocked-external",
      renderOk: false,
      navigationOk: false,
      inputOk: false,
      detail: (urlChallenge || receipt.navigationFailure || stderr || "external-gate").slice(0, 180),
    };
  }

  if (exitCode === 0 && !crashed && !timedOut && !receipt.errorPage && screenshotsValid) {
    return {
      status: "passed",
      renderOk: true,
      navigationOk,
      inputOk: true,
      detail: `steps=${receipt.journeySteps}, words=${receipt.visibleWords}, scale=${receipt.backingScale}x, nav=${receipt.navigations}`,
    };
  }

  const reason = timedOut
    ? "process-timeout"
    : crashed
      ? `signal:${signal}`
      : !screenshotsValid && exitCode === 0
        ? "missing-or-empty-native-screenshot"
        : stderr.trim() || receipt.navigationFailure || `exit-${String(exitCode)}`;

  return {
    status: "failed",
    renderOk,
    navigationOk,
    inputOk,
    detail: reason.slice(0, 180),
  };
}

function splitJourneyLog(journeyLog: string): string[] {
  if (journeyLog.trim() === "") return [];
  return journeyLog.split(" | ").map((s) => s.trim());
}

function stepMatches(observed: string, expected: ExpectedJourneyStep): boolean {
  if (expected.matchMode === "exact") return observed === expected.token;
  return observed.startsWith(expected.token);
}

function extractUrlOrigin(rawUrl: string): string {
  try {
    return new URL(rawUrl).origin.toLowerCase();
  } catch {
    return "";
  }
}

function normalizeUrlForComparison(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    const trimmedPath = parsed.pathname.replace(/\/+$/, "") || "/";
    return `${parsed.origin.toLowerCase()}${trimmedPath}${parsed.search}${parsed.hash}`;
  } catch {
    return rawUrl.trim();
  }
}

function isErrorOrNotFoundDestination(rawUrl: string): boolean {
  const lower = rawUrl.trim().toLowerCase();
  if (
    lower === "" ||
    lower.startsWith("about:") ||
    lower.startsWith("data:") ||
    detectChallengeUrl(rawUrl) !== ""
  ) {
    return true;
  }
  try {
    const pathname = new URL(rawUrl).pathname.toLowerCase();
    return (
      pathname === "/404" ||
      pathname.endsWith("/404") ||
      pathname === "/404.html" ||
      pathname.includes("/not-found")
    );
  } catch {
    return true;
  }
}

function isOriginAllowed(rawUrl: string, allowedOriginsLower: Set<string>): boolean {
  const origin = extractUrlOrigin(rawUrl);
  return origin !== "" && allowedOriginsLower.has(origin);
}

export interface StrictNativeClassificationInput {
  spec: PinnedJourneySpec;
  expectedSteps: ExpectedJourneyStep[];
  exitCode: number | null;
  signal: string | null;
  timedOut: boolean;
  receipt: ParsedNativeReceipt;
  stderr: string;
  beforeCapture: DecodedPngInspection;
  afterCapture: DecodedPngInspection;
  legacyScreenshotsValid: boolean;
  artifactDir?: string;
  expectedDestinationPrefix?: string;
}

export interface StrictNativeClassificationResult {
  legacy: NativeJourneyClassification;
  strict: NativeJourneyClassification;
  verification: NativeStrictVerification;
}

export function classifyNativeJourneyStrict(
  input: StrictNativeClassificationInput,
): StrictNativeClassificationResult {
  const { spec, expectedSteps, exitCode, signal, timedOut, receipt, stderr, beforeCapture, afterCapture } =
    input;
  const expectsNavigation = spec.input.kind === "navigate-same-origin-link";
  const legacy = classifyNativeJourneyOutcome(
    exitCode,
    signal,
    timedOut,
    receipt,
    stderr,
    input.legacyScreenshotsValid,
    expectsNavigation,
  );

  const allowedOriginsLower = new Set(spec.allowedOrigins.map((o) => o.toLowerCase()));
  const observedSteps = splitJourneyLog(receipt.journeyLog);
  const failureReasons: string[] = [];

  const crashed = (signal !== null && !timedOut) || receipt.crashed;
  const minChangedPixels = spec.input.kind === "text-input" ? 24 : 200;
  // Exclude the top native browser chrome strip (78pt * backingScale) so omnibox/toolbar
  // repaints alone cannot mask a frozen web viewport below chrome.
  const chromeRows = beforeCapture.valid
    ? Math.min(
        Math.floor(beforeCapture.height * 0.25),
        Math.round(NATIVE_CHROME_HEIGHT_PT * Math.max(1, receipt.backingScale)),
      )
    : 0;
  const captureDiff = comparePngCaptures(beforeCapture, afterCapture, minChangedPixels, chromeRows);

  // 1. Process & terminal receipt checks (`CloseReason::UserClosed` emitted on `close`; reject timeout/early exit).
  if (timedOut) failureReasons.push("process-timeout");
  if (crashed) failureReasons.push(`process-crashed:${signal ?? "receipt"}`);
  if (exitCode !== 0 && !timedOut && !crashed) failureReasons.push(`nonzero-exit:${String(exitCode)}`);
  if (receipt.errorPage) failureReasons.push("error-page-shown");
  if (receipt.closeReason === "timeout") {
    failureReasons.push("early-exit-timeout");
  } else if (receipt.closeReason !== "user-closed") {
    failureReasons.push(`missing-terminal-close-receipt:${receipt.closeReason || "empty"}`);
  }
  if (receipt.framesPresented <= 0) {
    failureReasons.push("zero-frames-presented");
  }

  // 2. Exact ordered step sequence + terminal close step.
  let orderedStepsOk =
    observedSteps.length === expectedSteps.length && receipt.journeySteps === expectedSteps.length;
  if (observedSteps.length !== expectedSteps.length) {
    failureReasons.push(`incomplete-journey-steps:${observedSteps.length}/${expectedSteps.length}`);
  } else if (receipt.journeySteps !== expectedSteps.length) {
    failureReasons.push(`journey-step-count-mismatch:${receipt.journeySteps}/${expectedSteps.length}`);
  }
  const minCompare = Math.min(observedSteps.length, expectedSteps.length);
  for (let i = 0; i < minCompare; i++) {
    if (!stepMatches(observedSteps[i], expectedSteps[i])) {
      orderedStepsOk = false;
      failureReasons.push(`step-sequence-mismatch@${i + 1}:${expectedSteps[i].label}`);
      break;
    }
  }
  const terminalCloseOk =
    observedSteps.length > 0 &&
    observedSteps[observedSteps.length - 1] === "close" &&
    receipt.closeReason === "user-closed";
  if (!terminalCloseOk && !failureReasons.includes("early-exit-timeout")) {
    failureReasons.push("missing-terminal-close");
  }

  // 3. Task-specific assertions + destination / in-page state verification.
  let taskAssertionsOk = true;
  let destinationStateOk = true;
  let observedDestUrl = "";

  const originAssertions = observedSteps
    .filter((s) => s.startsWith("assert_origin_allowed:"))
    .map((s) => s.slice("assert_origin_allowed:".length).trim().toLowerCase());
  for (const claimedOrigin of originAssertions) {
    if (!allowedOriginsLower.has(claimedOrigin)) {
      destinationStateOk = false;
      failureReasons.push(`wrong-destination:disallowed-origin:${claimedOrigin}`);
    }
  }

  if (spec.input.kind === "navigate-same-origin-link") {
    const omniboxIdx = observedSteps.indexOf("click_omnibox");
    const savedStep = observedSteps.find((s) => s.startsWith("save_url:"));
    const clickLinkIdx = observedSteps.findIndex((s) => s.startsWith("click_same_origin_link:"));
    const clickLinkStep = clickLinkIdx >= 0 ? observedSteps[clickLinkIdx] : undefined;
    const urlChangedIdx = observedSteps.findIndex((s) => s.startsWith("assert_url_changed:"));
    const urlChangedStep = urlChangedIdx >= 0 ? observedSteps[urlChangedIdx] : undefined;
    const clickBackIdx = observedSteps.indexOf("click_back");

    const clicksInOrder =
      omniboxIdx >= 0 &&
      clickLinkIdx > omniboxIdx &&
      urlChangedIdx > clickLinkIdx &&
      clickBackIdx > urlChangedIdx;
    if (!clicksInOrder) {
      taskAssertionsOk = false;
      failureReasons.push("skipped-click:required-click-sequence-missing");
    }
    if (receipt.navigations < 2) {
      taskAssertionsOk = false;
      failureReasons.push(`navigation-count-too-low:${receipt.navigations}`);
    }

    const savedUrl = savedStep ? savedStep.slice("save_url:".length).trim() : "";
    const destUrl = urlChangedStep ? urlChangedStep.slice("assert_url_changed:".length).trim() : "";
    observedDestUrl = destUrl;

    if (!destUrl) {
      destinationStateOk = false;
      failureReasons.push("missing-url-change-proof");
    } else {
      if (savedUrl && normalizeUrlForComparison(destUrl) === normalizeUrlForComparison(savedUrl)) {
        destinationStateOk = false;
        failureReasons.push("url-unchanged-after-click");
      }
      if (!isOriginAllowed(destUrl, allowedOriginsLower)) {
        destinationStateOk = false;
        failureReasons.push(
          `wrong-destination:origin-outside-allowed:${extractUrlOrigin(destUrl) || destUrl}`,
        );
      }
      if (isErrorOrNotFoundDestination(destUrl)) {
        destinationStateOk = false;
        failureReasons.push(`wrong-destination:error-or-not-found:${destUrl}`);
      }
      if (clickLinkStep) {
        const arrowIdx = clickLinkStep.lastIndexOf("->");
        const clickedHref = arrowIdx >= 0 ? clickLinkStep.slice(arrowIdx + 2).trim() : "";
        const clickedOrigin = extractUrlOrigin(clickedHref);
        if (clickedOrigin && !allowedOriginsLower.has(clickedOrigin)) {
          destinationStateOk = false;
          failureReasons.push("wrong-destination:clicked-origin-outside-allowed");
        }
      }
      if (
        input.expectedDestinationPrefix &&
        !destUrl.toLowerCase().startsWith(input.expectedDestinationPrefix.toLowerCase())
      ) {
        destinationStateOk = false;
        failureReasons.push("wrong-destination:expected-prefix-mismatch");
      }
    }

    const minDestWords = spec.postcondition.minDestinationWords ?? 10;
    const wordSteps = observedSteps.filter((s) => s.startsWith("assert_visible_words:"));
    if (wordSteps.length < 2) {
      taskAssertionsOk = false;
      failureReasons.push("missing-destination-words-assertion");
    } else {
      const destWordsMatch = /^assert_visible_words:(\d+)>=\d+/.exec(wordSteps[1]);
      const destWords = destWordsMatch ? Number.parseInt(destWordsMatch[1], 10) : 0;
      if (destWords < minDestWords) {
        destinationStateOk = false;
        failureReasons.push(`destination-words-too-low:${destWords}<${minDestWords}`);
      }
    }

    if (receipt.finalUrl && !isOriginAllowed(receipt.finalUrl, allowedOriginsLower)) {
      destinationStateOk = false;
      failureReasons.push("wrong-destination:final-url-outside-allowed");
    }
  } else if (spec.input.kind === "text-input") {
    const query = spec.input.textValue ?? "aux engine";
    const expectedText = (spec.postcondition.expectedTextFragment ?? query).toLowerCase();
    const omniboxIdx = observedSteps.indexOf("click_omnibox");
    const focusStepIdx = observedSteps.findIndex((s) => s.startsWith("focus_text_input:"));
    const typeStepIdx = observedSteps.findIndex(
      (s, idx) => idx > focusStepIdx && s.startsWith("type:"),
    );
    const focusedValIdx = observedSteps.findIndex((s) => s.startsWith("assert_focused_value:"));
    const focusedValStep = focusedValIdx >= 0 ? observedSteps[focusedValIdx] : undefined;

    if (omniboxIdx < 0 || focusStepIdx <= omniboxIdx) {
      taskAssertionsOk = false;
      failureReasons.push("skipped-click:missing-focus-text-input");
    }
    if (focusStepIdx < 0 || typeStepIdx <= focusStepIdx) {
      taskAssertionsOk = false;
      failureReasons.push("lost-focus:no-typed-text-after-focus");
    }
    if (!focusedValStep || focusedValIdx <= typeStepIdx) {
      taskAssertionsOk = false;
      destinationStateOk = false;
      failureReasons.push("lost-focus:missing-focused-value-assertion");
    } else {
      const observedVal = focusedValStep.slice("assert_focused_value:".length).trim().toLowerCase();
      if (!observedVal || !observedVal.includes(expectedText)) {
        taskAssertionsOk = false;
        destinationStateOk = false;
        failureReasons.push("lost-focus:focused-value-mismatch");
      }
    }
    if (receipt.navigations < 1) {
      taskAssertionsOk = false;
      failureReasons.push("navigation-count-too-low:0");
    }
    if (!receipt.finalUrl || !isOriginAllowed(receipt.finalUrl, allowedOriginsLower)) {
      destinationStateOk = false;
      failureReasons.push("wrong-destination:final-url-outside-allowed");
    }
  } else {
    const minScroll = spec.postcondition.minScrollDeltaPx ?? 80;
    const omniboxIdx = observedSteps.indexOf("click_omnibox");
    const scrollIdx = observedSteps.findIndex((s) => s.startsWith("scroll_down:"));
    const scrollAssertIdx = observedSteps.findIndex((s) => s.startsWith("assert_scroll_or_focus:"));
    const scrollAssertStep = scrollAssertIdx >= 0 ? observedSteps[scrollAssertIdx] : undefined;
    if (omniboxIdx < 0 || scrollIdx <= omniboxIdx) {
      taskAssertionsOk = false;
      failureReasons.push("skipped-click:missing-scroll-after-omnibox");
    }
    if (!scrollAssertStep || scrollAssertIdx <= scrollIdx) {
      taskAssertionsOk = false;
      destinationStateOk = false;
      failureReasons.push("missing-scroll-or-focus-assertion");
    } else {
      const match = /^assert_scroll_or_focus:sy=(-?\d+),focus=(true|false)$/.exec(scrollAssertStep);
      const sy = match ? Number.parseInt(match[1], 10) : 0;
      const hasFocus = match ? match[2] === "true" : false;
      if (!match || (sy < minScroll && !hasFocus)) {
        taskAssertionsOk = false;
        destinationStateOk = false;
        failureReasons.push(`scroll-and-focus-unchanged:sy=${sy},focus=${String(hasFocus)}`);
      }
    }
    if (receipt.navigations < 1) {
      taskAssertionsOk = false;
      failureReasons.push("navigation-count-too-low:0");
    }
    if (!receipt.finalUrl || !isOriginAllowed(receipt.finalUrl, allowedOriginsLower)) {
      destinationStateOk = false;
      failureReasons.push("wrong-destination:final-url-outside-allowed");
    }
  }

  // 4. Fresh, decodable, non-blank, and visually distinct before/after PNG captures.
  if (beforeCapture.stale) {
    failureReasons.push("stale-before-capture");
  } else if (!beforeCapture.valid) {
    failureReasons.push(`invalid-before-capture:${beforeCapture.reason}`);
  }
  if (afterCapture.stale) {
    failureReasons.push("stale-after-capture");
  } else if (!afterCapture.valid) {
    failureReasons.push(`invalid-after-capture:${afterCapture.reason}`);
  }
  if (beforeCapture.valid && afterCapture.valid && afterCapture.mtimeMs < beforeCapture.mtimeMs) {
    failureReasons.push("stale-after-capture-order");
  }
  if (beforeCapture.valid && afterCapture.valid && !captureDiff.distinct) {
    destinationStateOk = false;
    failureReasons.push(`frozen-page:${captureDiff.reason}`);
  }

  const urlChallenge =
    (receipt.finalUrl ? detectChallengeUrl(receipt.finalUrl) : "") ||
    (observedDestUrl ? detectChallengeUrl(observedDestUrl) : "");
  // Evaluate text-level external gate tokens strictly against error text with URLs stripped
  // so domain names like cloudflare.com never misclassify engine failures as blocked-external.
  const errorTextNoUrls = `${receipt.navigationFailure} ${stderr}`
    .replaceAll(/https?:\/\/\S+/gi, "")
    .toLowerCase();
  const externalGate =
    urlChallenge !== "" ||
    errorTextNoUrls.includes("http 403") ||
    errorTextNoUrls.includes("http 429") ||
    errorTextNoUrls.includes("http 401") ||
    errorTextNoUrls.includes("js_challenge") ||
    errorTextNoUrls.includes("err_cert") ||
    errorTextNoUrls.includes("tls certificate") ||
    errorTextNoUrls.includes("cloudflare challenge") ||
    errorTextNoUrls.includes("attention required");

  const renderOk =
    !crashed &&
    !timedOut &&
    !receipt.errorPage &&
    receipt.framesPresented > 0 &&
    beforeCapture.valid &&
    afterCapture.valid &&
    observedSteps.includes("assert_no_error_page:ok");
  const navigationOk = expectsNavigation
    ? !crashed &&
      !timedOut &&
      receipt.navigations >= 2 &&
      destinationStateOk &&
      captureDiff.distinct
    : renderOk && receipt.navigations >= 1 && destinationStateOk;
  const inputOk =
    !crashed &&
    !timedOut &&
    orderedStepsOk &&
    terminalCloseOk &&
    taskAssertionsOk &&
    captureDiff.distinct;

  let strictStatus: NativeJourneyStatus;
  let strictDetail: string;

  if (externalGate && (exitCode !== 0 || urlChallenge !== "" || failureReasons.length > 0)) {
    strictStatus = "blocked-external";
    strictDetail = (urlChallenge || receipt.navigationFailure || stderr || "external-gate").slice(
      0,
      180,
    );
  } else if (failureReasons.length === 0 && renderOk && navigationOk && inputOk) {
    strictStatus = "passed";
    strictDetail =
      `strict-ok steps=${observedSteps.length}/${expectedSteps.length}, words=${receipt.visibleWords}, ` +
      `scale=${receipt.backingScale}x, nav=${receipt.navigations}, diff=${(captureDiff.pixelDiffRatio * 100).toFixed(2)}%`;
  } else {
    strictStatus = "failed";
    const primaryError = stderr.trim() || receipt.navigationFailure;
    const summary = failureReasons.join("; ");
    strictDetail = (primaryError ? `${summary} | ${primaryError}` : summary).slice(0, 180);
  }

  return {
    legacy,
    strict: {
      status: strictStatus,
      renderOk,
      navigationOk,
      inputOk,
      detail: strictDetail,
    },
    verification: {
      legacyStatus: legacy.status,
      strictStatus,
      closeReason: receipt.closeReason,
      framesPresented: receipt.framesPresented,
      expectedStepCount: expectedSteps.length,
      observedStepCount: observedSteps.length,
      orderedStepsOk,
      terminalCloseOk,
      taskAssertionsOk,
      destinationStateOk,
      beforeCaptureValid: beforeCapture.valid && !beforeCapture.stale,
      afterCaptureValid: afterCapture.valid && !afterCapture.stale,
      capturesDistinct: captureDiff.distinct,
      pixelDiffRatio: captureDiff.pixelDiffRatio,
      failureReasons,
      artifactDir: input.artifactDir ?? "",
    },
  };
}

export function resolveAeShellBinary(repoRoot: string, overridePath: string): string {
  if (overridePath) {
    const resolved = resolve(overridePath);
    if (resolved.endsWith(".app")) {
      const appExec = join(resolved, "Contents", "MacOS", "Aux Engine Preview");
      if (!existsSync(appExec)) {
        throw new Error(`macOS app executable not found at ${appExec}`);
      }
      return appExec;
    }
    if (!existsSync(resolved)) {
      throw new Error(`ae-shell binary not found at ${resolved}`);
    }
    return resolved;
  }
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  const releaseBin = join(targetDir, "release", "ae-shell");
  const debugBin = join(targetDir, "debug", "ae-shell");
  if (existsSync(releaseBin)) return releaseBin;
  if (existsSync(debugBin)) return debugBin;
  throw new Error(
    `ae-shell binary not found at ${releaseBin} or ${debugBin}. Build with cargo build -p ae-shell.`,
  );
}

function readBinaryIdentity(binaryPath: string): NativeBinaryIdentity {
  const binarySha256 = createHash("sha256").update(readFileSync(binaryPath)).digest("hex");
  let machoUuid = "";
  if (process.platform === "darwin") {
    try {
      const out = execFileSync("dwarfdump", ["--uuid", binaryPath], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      });
      const match = /UUID:\s*([0-9A-Fa-f-]+)/.exec(out);
      if (match) machoUuid = match[1];
    } catch {
      // dwarfdump unavailable or non-Mach-O binary.
    }
  }
  const isAppBundle = binaryPath.includes(".app/Contents/MacOS/");
  const targetLabel = isAppBundle ? "Aux Engine Preview.app" : basename(binaryPath);
  return { targetLabel, binarySha256, machoUuid };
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

function isLegacyScreenshotValid(path: string): boolean {
  if (!existsSync(path)) return false;
  return statSync(path).size > 1000;
}

function removeFileIfExists(path: string): void {
  if (existsSync(path)) {
    unlinkSync(path);
  }
}

export interface CaptureArtifactSummary {
  valid: boolean;
  stale: boolean;
  reason: string;
  width: number;
  height: number;
  fileBytes: number;
  uniqueColors: number;
  nonDominantRatio: number;
  contentHash: string;
}

export interface JourneyArtifactReceipt {
  id: string;
  url: string;
  inputKind: PinnedJourneySpec["input"]["kind"];
  exitCode: number | null;
  signal: string | null;
  timedOut: boolean;
  elapsedMs: number;
  receipt: ParsedNativeReceipt;
  beforeCapture: CaptureArtifactSummary;
  afterCapture: CaptureArtifactSummary;
  legacy: NativeJourneyClassification;
  strict: NativeJourneyClassification;
  verification: NativeStrictVerification;
}

export interface PersistedJourneyArtifacts {
  artifactDir: string;
  scriptPath: string;
  stdoutPath: string;
  stderrPath: string;
  receiptPath: string;
}

export function writeJourneyArtifacts(
  artifactDir: string,
  scriptText: string,
  stdout: string,
  stderr: string,
  receiptSummary: JourneyArtifactReceipt,
): PersistedJourneyArtifacts {
  mkdirSync(artifactDir, { recursive: true });
  const scriptPath = join(artifactDir, "script.journey");
  const stdoutPath = join(artifactDir, "stdout.txt");
  const stderrPath = join(artifactDir, "stderr.txt");
  const receiptPath = join(artifactDir, "receipt.json");
  writeFileSync(scriptPath, scriptText);
  writeFileSync(stdoutPath, stdout);
  writeFileSync(stderrPath, stderr);
  writeFileSync(receiptPath, `${JSON.stringify(receiptSummary, null, 2)}\n`);
  return { artifactDir, scriptPath, stdoutPath, stderrPath, receiptPath };
}

const activeChildPids = new Set<number>();

function terminateChildGroup(pid: number | undefined): void {
  if (pid === undefined || pid <= 0) return;
  try {
    if (process.platform !== "win32") {
      // Negative PID terminates the entire POSIX process group (ae-shell + child ae-renderer).
      process.kill(-pid, "SIGKILL");
    } else {
      process.kill(pid, "SIGKILL");
    }
  } catch {
    // Process already exited.
  }
}

function cleanupAllActiveChildren(): void {
  for (const pid of activeChildPids) {
    terminateChildGroup(pid);
  }
  activeChildPids.clear();
}

function onTerminationSignal(): void {
  cleanupAllActiveChildren();
  process.exit(130);
}

async function runSingleNativeJourney(
  binaryPath: string,
  spec: PinnedJourneySpec,
  workDir: string,
  shotsDir: string,
  artifactsRoot: string,
  width: number,
  height: number,
  theme: string,
): Promise<NativeJourneyEntry> {
  const prefix = `${String(spec.rank).padStart(3, "0")}-${spec.id}`;
  const beforeShot = join(shotsDir, `${prefix}.before.png`);
  const afterShot = join(shotsDir, `${prefix}.after.png`);
  const scriptPath = join(workDir, `${prefix}.journey`);
  const artifactDir = join(artifactsRoot, prefix);

  // Prevent stale screenshots from a previous run from masking a failed capture.
  removeFileIfExists(beforeShot);
  removeFileIfExists(afterShot);

  const translated = translatePinnedJourneyToNativeScript(spec, beforeShot, afterShot);
  writeFileSync(scriptPath, translated.scriptText);

  const windowBudgetMs = translated.expectsNavigation
    ? Math.max(90_000, spec.timeoutMs * 3)
    : Math.max(45_000, spec.timeoutMs * 2);
  const hardTimeoutMs = windowBudgetMs + 25_000;
  const started = Date.now();

  const procResult = await new Promise<{
    exitCode: number | null;
    signal: string | null;
    timedOut: boolean;
    stdout: string;
    stderr: string;
  }>((resolveRun) => {
    const child = spawn(
      binaryPath,
      [
        "window",
        "--width",
        String(width),
        "--height",
        String(height),
        "--theme",
        theme,
        "--timeout-ms",
        String(windowBudgetMs),
        "--script",
        scriptPath,
      ],
      {
        detached: process.platform !== "win32",
        stdio: ["ignore", "pipe", "pipe"],
        env: { ...process.env, TMPDIR: workDir },
      },
    );
    const pid = child.pid;
    if (pid !== undefined) activeChildPids.add(pid);

    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let settled = false;

    const finish = (exitCode: number | null, signal: string | null): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (pid !== undefined) {
        activeChildPids.delete(pid);
        terminateChildGroup(pid);
      }
      resolveRun({ exitCode, signal, timedOut, stdout, stderr });
    };

    const timer = setTimeout(() => {
      timedOut = true;
      terminateChildGroup(pid);
    }, hardTimeoutMs);

    child.stdout.on("data", (chunk: Buffer) => {
      if (stdout.length < 65_536) stdout += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk: Buffer) => {
      if (stderr.length < 65_536) stderr += chunk.toString("utf8");
    });
    child.once("error", (err) => {
      stderr = err.message;
      finish(null, "SPAWN");
    });
    child.once("close", (exitCode, signal) => {
      finish(exitCode, signal);
    });
  });

  const elapsedMs = Date.now() - started;
  const receipt = parseNativeReceipt(procResult.stdout);
  const minWidth = Math.min(MIN_CAPTURE_WIDTH, width);
  const minHeight = Math.min(MIN_CAPTURE_HEIGHT, height);
  const minFreshMtimeMs = started - 50;
  const beforeCapture = inspectPngCapture(beforeShot, minWidth, minHeight, minFreshMtimeMs);
  const afterCapture = inspectPngCapture(afterShot, minWidth, minHeight, minFreshMtimeMs);
  const legacyShotsValid = isLegacyScreenshotValid(beforeShot) && isLegacyScreenshotValid(afterShot);

  const classified = classifyNativeJourneyStrict({
    spec,
    expectedSteps: translated.expectedSteps,
    exitCode: procResult.exitCode,
    signal: procResult.signal,
    timedOut: procResult.timedOut,
    receipt,
    stderr: procResult.stderr,
    beforeCapture,
    afterCapture,
    legacyScreenshotsValid: legacyShotsValid,
    artifactDir,
  });

  // Always persist per-journey failure/timeout/pass artifacts for post-mortem inspection.
  writeJourneyArtifacts(artifactDir, translated.scriptText, procResult.stdout, procResult.stderr, {
    id: spec.id,
    url: spec.initialUrl,
    inputKind: spec.input.kind,
    exitCode: procResult.exitCode,
    signal: procResult.signal,
    timedOut: procResult.timedOut,
    elapsedMs,
    receipt,
    beforeCapture: {
      valid: beforeCapture.valid,
      stale: beforeCapture.stale,
      reason: beforeCapture.reason,
      width: beforeCapture.width,
      height: beforeCapture.height,
      fileBytes: beforeCapture.fileBytes,
      uniqueColors: beforeCapture.uniqueColors,
      nonDominantRatio: beforeCapture.nonDominantRatio,
      contentHash: beforeCapture.contentHash,
    },
    afterCapture: {
      valid: afterCapture.valid,
      stale: afterCapture.stale,
      reason: afterCapture.reason,
      width: afterCapture.width,
      height: afterCapture.height,
      fileBytes: afterCapture.fileBytes,
      uniqueColors: afterCapture.uniqueColors,
      nonDominantRatio: afterCapture.nonDominantRatio,
      contentHash: afterCapture.contentHash,
    },
    legacy: classified.legacy,
    strict: classified.strict,
    verification: classified.verification,
  });

  return {
    id: spec.id,
    url: spec.initialUrl,
    priority: spec.priority,
    status: classified.strict.status,
    renderOk: classified.strict.renderOk,
    scriptsExecuted: receipt.scriptsExecuted,
    scriptErrors: receipt.scriptErrors,
    navigationOk: classified.strict.navigationOk,
    inputOk: classified.strict.inputOk,
    crashed: (procResult.signal !== null && !procResult.timedOut) || receipt.crashed,
    timedOut: procResult.timedOut || receipt.closeReason === "timeout",
    elapsedMs,
    screenshotPath: afterCapture.valid ? afterShot : beforeCapture.valid ? beforeShot : "",
    detail: classified.strict.detail,
    strictVerification: classified.verification,
  };
}

interface CliOptions {
  manifestPath: string;
  binaryPath: string;
  shellTarget: string;
  chromeVersion: string;
  engineShaOverride: string;
  runAll: boolean;
  priorityOnly: boolean;
  siteFilter: Set<string> | null;
  batch: BatchSlice | null;
  resumePath: string;
  headlessReportPath: string;
  runLabel: string;
  width: number;
  height: number;
  theme: string;
  outDir: string;
  saveEvidencePath: string;
}

function parseCli(repoRoot: string): CliOptions {
  const args = process.argv.slice(2);
  let manifestPath = join(repoRoot, "evidence/compat-lab/journeys-100.json");
  let binaryPath = "";
  let shellTarget = "";
  let chromeVersion = "";
  let engineShaOverride = "";
  let runAll = false;
  let priorityOnly = false;
  let siteFilter: Set<string> | null = null;
  let batch: BatchSlice | null = null;
  let resumePath = "";
  let headlessReportPath = "";
  let runLabel = `native-journeys-${new Date().toISOString().replaceAll(":", "-").slice(0, 19)}`;
  let width = 1120;
  let height = 760;
  let theme = "light";
  let outDir = "";
  let saveEvidencePath = "";

  for (let i = 0; i < args.length; i++) {
    const flag = args[i];
    if (flag === "--manifest" && i + 1 < args.length) {
      manifestPath = resolve(args[++i]);
    } else if ((flag === "--binary" || flag === "--app") && i + 1 < args.length) {
      binaryPath = resolve(args[++i]);
    } else if (flag === "--shell-target" && i + 1 < args.length) {
      shellTarget = args[++i];
    } else if (flag === "--chrome-version" && i + 1 < args.length) {
      chromeVersion = args[++i];
    } else if (flag === "--engine-sha" && i + 1 < args.length) {
      engineShaOverride = args[++i];
    } else if (flag === "--all") {
      runAll = true;
    } else if (flag === "--priority-only") {
      priorityOnly = true;
    } else if (flag === "--sites" && i + 1 < args.length) {
      siteFilter = new Set(args[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (flag === "--batch" && i + 1 < args.length) {
      batch = parseBatchSpec(args[++i]);
    } else if (flag === "--resume" && i + 1 < args.length) {
      resumePath = resolve(args[++i]);
    } else if (flag === "--headless-report" && i + 1 < args.length) {
      headlessReportPath = resolve(args[++i]);
    } else if (flag === "--label" && i + 1 < args.length) {
      runLabel = args[++i];
    } else if (flag === "--width" && i + 1 < args.length) {
      width = Number(args[++i]);
    } else if (flag === "--height" && i + 1 < args.length) {
      height = Number(args[++i]);
    } else if (flag === "--theme" && i + 1 < args.length) {
      theme = args[++i];
    } else if (flag === "--out-dir" && i + 1 < args.length) {
      outDir = resolve(args[++i]);
    } else if (flag === "--save-evidence" && i + 1 < args.length) {
      saveEvidencePath = resolve(args[++i]);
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
    manifestPath,
    binaryPath,
    shellTarget,
    chromeVersion,
    engineShaOverride,
    runAll,
    priorityOnly,
    siteFilter,
    batch,
    resumePath,
    headlessReportPath,
    runLabel,
    width,
    height,
    theme,
    outDir,
    saveEvidencePath,
  };
}

function sanitizeEntry(entry: NativeJourneyEntry, stripLocalPaths: boolean): NativeJourneyEntry {
  const row: NativeJourneyEntry = {
    id: entry.id,
    url: entry.url,
    priority: entry.priority,
    status: entry.status,
    renderOk: entry.renderOk,
    scriptsExecuted: entry.scriptsExecuted,
    scriptErrors: entry.scriptErrors,
    navigationOk: entry.navigationOk,
    inputOk: entry.inputOk,
    crashed: entry.crashed,
    timedOut: entry.timedOut,
    elapsedMs: entry.elapsedMs,
    screenshotPath: stripLocalPaths ? "" : entry.screenshotPath,
    detail: entry.detail,
  };
  if (entry.strictVerification !== undefined) {
    const v = entry.strictVerification;
    row.strictVerification = {
      legacyStatus: v.legacyStatus,
      strictStatus: v.strictStatus,
      closeReason: v.closeReason,
      framesPresented: v.framesPresented,
      expectedStepCount: v.expectedStepCount,
      observedStepCount: v.observedStepCount,
      orderedStepsOk: v.orderedStepsOk,
      terminalCloseOk: v.terminalCloseOk,
      taskAssertionsOk: v.taskAssertionsOk,
      destinationStateOk: v.destinationStateOk,
      beforeCaptureValid: v.beforeCaptureValid,
      afterCaptureValid: v.afterCaptureValid,
      capturesDistinct: v.capturesDistinct,
      pixelDiffRatio: v.pixelDiffRatio,
      failureReasons: v.failureReasons,
      artifactDir: stripLocalPaths ? "" : v.artifactDir,
    };
  }
  return row;
}

function buildValidatedReport(
  opts: CliOptions,
  engineSha: string,
  binaryIdentity: NativeBinaryIdentity,
  entries: NativeJourneyEntry[],
  stripLocalPaths: boolean,
): NativeJourneyReport {
  const shellTarget = opts.shellTarget || binaryIdentity.targetLabel;
  const sanitizedEntries = entries.map((e) => sanitizeEntry(e, stripLocalPaths));
  const dual = summarizeNativeJourneyDual(sanitizedEntries);
  const rawReport = asObject(
    parseJsonValue(
      JSON.stringify({
        schema: NATIVE_JOURNEY_REPORT_SCHEMA_V3,
        scoringVersion: NATIVE_SCORING_STRICT,
        legacyScoringVersion: NATIVE_SCORING_LEGACY,
        runLabel: opts.runLabel,
        generatedAt: new Date().toISOString(),
        engineSha,
        shellTarget,
        chromeVersion: opts.chromeVersion,
        binaryIdentity,
        viewport: { width: opts.width, height: opts.height, dpr: 2 },
        dualScoringSummary: dual,
        journeys: sanitizedEntries,
      }),
      "native-journey-report",
    ),
    "native-journey-report",
  );
  return parseNativeJourneyReport(rawReport);
}

async function runCli(): Promise<void> {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const gitState = probeGit(repoRoot);
  const startedAt = nowRfc3339Utc();
  const opts = parseCli(repoRoot);
  const manifest = loadJourneyManifest(opts.manifestPath);
  const binaryPath = resolveAeShellBinary(repoRoot, opts.binaryPath);
  const binaryIdentity = readBinaryIdentity(binaryPath);
  const engineSha = opts.engineShaOverride || readEngineSha(repoRoot);

  const selected = selectJourneysForRun(
    manifest.journeys,
    opts.runAll ? false : opts.priorityOnly,
    opts.runAll ? null : opts.siteFilter,
    opts.batch,
  );
  if (selected.length === 0) {
    throw new Error("No pinned journeys matched selection");
  }

  const completedById = new Map<string, NativeJourneyEntry>();
  if (opts.resumePath && existsSync(opts.resumePath)) {
    const prior = loadNativeJourneyReport(opts.resumePath);
    for (const entry of prior.journeys) {
      completedById.set(entry.id, entry);
    }
    console.log(
      `native-journey-lab: loaded ${completedById.size} prior results from ${opts.resumePath}`,
    );
  }

  const workDir = join(opts.outDir, "scripts");
  const shotsDir = join(opts.outDir, "screenshots");
  const artifactsRoot = join(opts.outDir, "artifacts");
  const outReport = join(opts.outDir, "native-journey-report.json");
  mkdirSync(workDir, { recursive: true });
  mkdirSync(shotsDir, { recursive: true });
  mkdirSync(artifactsRoot, { recursive: true });

  process.on("SIGINT", onTerminationSignal);
  process.on("SIGTERM", onTerminationSignal);

  const toRun = selected.filter((spec) => !completedById.has(spec.id));
  console.log(
    `native-journey-lab (${NATIVE_SCORING_STRICT}): ${toRun.length} to run ` +
      `(${selected.length} selected, ${completedById.size} resumed) via ${binaryIdentity.targetLabel} ` +
      `(${opts.width}x${opts.height}, theme=${opts.theme}, engineSha=${engineSha.slice(0, 9)})`,
  );

  try {
    const runSeq = async (idx: number): Promise<void> => {
      if (idx >= toRun.length) return;
      const spec = toRun[idx];
      const entry = await runSingleNativeJourney(
        binaryPath,
        spec,
        workDir,
        shotsDir,
        artifactsRoot,
        opts.width,
        opts.height,
        opts.theme,
      );
      completedById.set(spec.id, entry);
      const checkpoint = buildValidatedReport(
        opts,
        engineSha,
        binaryIdentity,
        mergeResumedJourneys(manifest.journeys, completedById),
        false,
      );
      writeFileSync(outReport, `${JSON.stringify(checkpoint, null, 2)}\n`);
      const legacyTag = entry.strictVerification
        ? ` legacy=${entry.strictVerification.legacyStatus}`
        : "";
      console.log(
        `[${idx + 1}/${toRun.length}] #${spec.rank} ${spec.id} -> ${entry.status}${legacyTag} ` +
          `(scripts=${entry.scriptsExecuted}/${entry.scriptErrors}, ${entry.elapsedMs}ms) | ${entry.detail}`,
      );
      await runSeq(idx + 1);
    };
    await runSeq(0);
  } finally {
    cleanupAllActiveChildren();
    process.off("SIGINT", onTerminationSignal);
    process.off("SIGTERM", onTerminationSignal);
  }

  const finalOrdered =
    opts.resumePath || opts.batch
      ? mergeResumedJourneys(manifest.journeys, completedById)
      : mergeResumedJourneys(selected, completedById);
  const report = buildValidatedReport(opts, engineSha, binaryIdentity, finalOrdered, false);
  const dual = summarizeNativeJourneyDual(report.journeys);
  writeFileSync(outReport, `${JSON.stringify(report, null, 2)}\n`);

  if (opts.saveEvidencePath) {
    const sanitized = buildValidatedReport(opts, engineSha, binaryIdentity, finalOrdered, true);
    mkdirSync(dirname(opts.saveEvidencePath), { recursive: true });
    writeFileSync(opts.saveEvidencePath, `${JSON.stringify(sanitized, null, 2)}\n`);
  }
  const endedAt = nowRfc3339Utc();
  const receiptTarget = opts.saveEvidencePath || outReport;
  const isSubset = !opts.runAll && (opts.priorityOnly || opts.siteFilter !== null || opts.batch !== null);
  writeReceiptForFile(receiptTarget, {
    gate: `native-journeys/${manifest.journeys.length}`,
    repoRoot,
    binaryPath,
    argv: [process.argv[0] ?? "node", ...process.argv.slice(1)],
    startedAt,
    endedAt,
    corpus: makeCorpus("journeys-100", null, sha256File(opts.manifestPath)),
    selection: makeSelection(
      isSubset ? "subset" : "full",
      isSubset ? opts.runLabel : null,
      manifest.journeys.length,
    ),
    counts: makeCounts({
      pass: dual.strict.allPassed,
      fail: dual.strict.allFailed,
      skip: dual.strict.allBlockedExternal,
    }),
    processModel: "native-window",
    gitState,
  });

  console.log("--- NATIVE JOURNEY SUMMARY (v3-strict vs v1-native-legacy on identical inputs) ---");
  console.log(
    `Strict (${NATIVE_SCORING_STRICT}): ${dual.strict.allPassed}/${dual.strict.allDenominator} passed, ` +
      `${dual.strict.allFailed} failed, ${dual.strict.allBlockedExternal} blocked-external | ` +
      `reachable ${dual.strict.matchedReachablePassed}/${dual.strict.matchedReachableDenominator} (${dual.strict.matchedReachablePassRatePct}%)`,
  );
  console.log(
    `Legacy (${NATIVE_SCORING_LEGACY}): ${dual.legacy.allPassed}/${dual.legacy.allDenominator} passed, ` +
      `${dual.legacy.allFailed} failed, ${dual.legacy.allBlockedExternal} blocked-external | ` +
      `harness corrections: ${dual.harnessCorrections.legacyPassedStrictFailed} (${dual.harnessCorrections.legacyPassedStrictFailedIds.join(", ") || "none"})`,
  );
  if (opts.headlessReportPath && existsSync(opts.headlessReportPath)) {
    const headlessObj = asObject(
      parseJsonValue(readFileSync(opts.headlessReportPath, "utf8"), opts.headlessReportPath),
      opts.headlessReportPath,
    );
    const overlap = computeNativeHeadlessOverlap(report, headlessObj);
    console.log(
      `Overlap vs headless (strict): ${overlap.nativePassedOnRecognizableDesktop}/${overlap.matchedSiteCount} ` +
        `native passed on recognizable desktop (priority: ${overlap.nativePassedOnPriorityRecognizableDesktop}, ` +
        `headless recognizable: ${overlap.headlessRecognizableDesktop}/${overlap.headlessDenominator})`,
    );
  }
  console.log(`Saved: ${opts.saveEvidencePath || outReport}`);
}

const isMain = process.argv[1] && resolve(process.argv[1]) === resolve(import.meta.filename);
if (isMain) {
  await runCli();
}
