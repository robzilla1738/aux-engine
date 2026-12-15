// Headless Aux Engine runner & error/diagnostic classifier.

import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

import {
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalNumber,
  optionalString,
  parseJsonValue,
  type JsonObject,
} from "./json-schema.ts";

export interface AuxInteractionProbe {
  scrollStartY: number;
  scrollAfterY: number;
  focusableCount: number;
  focusedCount: number;
  clickableCount: number;
  clickedCount: number;
  linkCount: number;
  validLinkHrefs: number;
  formControlsProbed: number;
  formControlsUpdated: number;
  postInteractionErrors: number;
  probeErrorMessages: string[];
}

export interface AuxTelemetry {
  schema: number;
  elapsedUs: number;
  error: string;
  width: number;
  height: number;
  pngBytes: number;
  scriptsExecuted: number;
  scriptErrors: number;
  scriptErrorMessages: string[];
  consoleMessages: string[];
  reftestWait: boolean;
  resourceFailures: number;
  resourceTimeouts: number;
  resourceErrorMessages: string[];
  stylesheets: number;
  inertStylesheets: number;
  resolvedElements: number;
  fragments: number;
  droppedOutOfFlow: number;
  missingElementStyles: number;
  displayItems: number;
  glyphRuns: number;
  sceneCommands: number;
  unsupportedSvgElements: number;
  interactionProbe: AuxInteractionProbe | null;
}

export interface AuxRunResult {
  ok: boolean;
  exitCode: number | null;
  signal: string | null;
  timedOut: boolean;
  crashed: boolean;
  elapsedMs: number;
  stderr: string;
  stdout: string;
  failureCategory: string;
  failureSignature: string;
  reproCommand: string;
  screenshotPath: string;
  reportPath: string;
  telemetry: AuxTelemetry | null;
}

export function resolveAuxHeadlessBinary(repoRoot: string): string {
  const targetDir = process.env.CARGO_TARGET_DIR
    ? resolve(repoRoot, process.env.CARGO_TARGET_DIR)
    : join(repoRoot, "target");
  const releaseBin = join(targetDir, "release", "ae-shell-headless");
  const debugBin = join(targetDir, "debug", "ae-shell-headless");
  if (existsSync(releaseBin)) return releaseBin;
  if (existsSync(debugBin)) return debugBin;
  throw new Error(
    `ae-shell-headless binary not found at ${releaseBin} or ${debugBin}. Build with cargo build -p ae-shell-headless.`,
  );
}

function emptyTelemetry(): AuxTelemetry {
  return {
    schema: 1,
    elapsedUs: 0,
    error: "",
    width: 0,
    height: 0,
    pngBytes: 0,
    scriptsExecuted: 0,
    scriptErrors: 0,
    scriptErrorMessages: [],
    consoleMessages: [],
    reftestWait: false,
    resourceFailures: 0,
    resourceTimeouts: 0,
    resourceErrorMessages: [],
    stylesheets: 0,
    inertStylesheets: 0,
    resolvedElements: 0,
    fragments: 0,
    droppedOutOfFlow: 0,
    missingElementStyles: 0,
    displayItems: 0,
    glyphRuns: 0,
    sceneCommands: 0,
    unsupportedSvgElements: 0,
    interactionProbe: null,
  };
}

const PROBE_SUPPORT_CACHE = new Map<string, boolean>();

export function supportsProbeInteractions(binaryPath: string): boolean {
  const cached = PROBE_SUPPORT_CACHE.get(binaryPath);
  if (cached !== undefined) return cached;
  const probe = spawnSync(binaryPath, [], { encoding: "utf8", timeout: 5000 });
  const text = `${probe.stdout ?? ""}\n${probe.stderr ?? ""}`;
  const supported = text.includes("--probe-interactions");
  PROBE_SUPPORT_CACHE.set(binaryPath, supported);
  return supported;
}

function parseInteractionProbe(parsed: JsonObject): AuxInteractionProbe | null {
  const raw = parsed.interaction_probe;
  if (raw === undefined || raw === null) return null;
  const obj = asObject(raw, "interaction_probe");
  return {
    scrollStartY: optionalNumber(obj, "scroll_start_y", 0),
    scrollAfterY: optionalNumber(obj, "scroll_after_y", 0),
    focusableCount: optionalNumber(obj, "focusable_count", 0),
    focusedCount: optionalNumber(obj, "focused_count", 0),
    clickableCount: optionalNumber(obj, "clickable_count", 0),
    clickedCount: optionalNumber(obj, "clicked_count", 0),
    linkCount: optionalNumber(obj, "link_count", 0),
    validLinkHrefs: optionalNumber(obj, "valid_link_hrefs", 0),
    formControlsProbed: optionalNumber(obj, "form_controls_probed", 0),
    formControlsUpdated: optionalNumber(obj, "form_controls_updated", 0),
    postInteractionErrors: optionalNumber(obj, "post_interaction_errors", 0),
    probeErrorMessages: readStringList(obj, "probe_error_messages", 10),
  };
}

function readStringList(obj: JsonObject, key: string, maxItems: number): string[] {
  const val = obj[key];
  if (!Array.isArray(val)) return [];
  const out: string[] = [];
  for (const item of val) {
    if (out.length >= maxItems) break;
    out.push(asString(item, `${key}[]`).slice(0, 220));
  }
  return out;
}

function parseAuxReport(path: string): AuxTelemetry | null {
  if (!existsSync(path)) return null;
  const parsed = asObject(parseJsonValue(readFileSync(path, "utf8"), "aux-report"), "aux-report");
  const out = emptyTelemetry();
  out.schema = asNumber(parsed.schema, "aux.schema");
  out.elapsedUs = optionalNumber(parsed, "elapsed_us", 0);
  out.error = optionalString(parsed, "error", "");
  if (out.error) return out;
  out.width = optionalNumber(parsed, "width", 0);
  out.height = optionalNumber(parsed, "height", 0);
  out.pngBytes = optionalNumber(parsed, "png_bytes", 0);
  out.scriptsExecuted = optionalNumber(parsed, "scripts_executed", 0);
  out.scriptErrors = optionalNumber(parsed, "script_errors", 0);
  out.scriptErrorMessages = readStringList(parsed, "script_error_messages", 10);
  out.consoleMessages = readStringList(parsed, "console_messages", 10);
  out.reftestWait = parsed.reftest_wait === undefined ? false : asBoolean(parsed.reftest_wait, "reftest_wait");
  out.resourceFailures = optionalNumber(parsed, "resource_failures", 0);
  out.resourceTimeouts = optionalNumber(parsed, "resource_timeouts", 0);
  out.resourceErrorMessages = readStringList(parsed, "resource_error_messages", 10);
  out.stylesheets = optionalNumber(parsed, "stylesheets", 0);
  out.inertStylesheets = optionalNumber(parsed, "inert_stylesheets", 0);
  out.resolvedElements = optionalNumber(parsed, "resolved_elements", 0);
  out.fragments = optionalNumber(parsed, "fragments", 0);
  out.droppedOutOfFlow = optionalNumber(parsed, "dropped_out_of_flow", 0);
  out.missingElementStyles = optionalNumber(parsed, "missing_element_styles", 0);
  out.displayItems = optionalNumber(parsed, "display_items", 0);
  out.glyphRuns = optionalNumber(parsed, "glyph_runs", 0);
  out.sceneCommands = optionalNumber(parsed, "scene_commands", 0);
  out.unsupportedSvgElements = optionalNumber(parsed, "unsupported_svg_elements", 0);
  out.interactionProbe = parseInteractionProbe(parsed);
  return out;
}

export interface AuxErrorClass {
  category: string;
  signature: string;
}

export function classifyAuxError(
  rawError: string,
  timedOut: boolean,
  signal: string | null,
): AuxErrorClass {
  if (timedOut) {
    return { category: "engine-timeout", signature: "process-timeout" };
  }
  if (signal) {
    return { category: "engine-crash", signature: `signal:${signal}` };
  }
  const msg = rawError.trim();
  if (!msg) return { category: "unknown-error", signature: "empty-error" };

  if (msg.includes("returned HTTP ")) {
    const codeMatch = /returned HTTP (\d{3})/.exec(msg);
    const code = codeMatch ? codeMatch[1] : "xxx";
    if (code === "403" || code === "429") {
      return { category: "bot-or-http-blocked", signature: `http-${code}` };
    }
    return { category: "network-http-status", signature: `http-${code}` };
  }
  if (msg.includes("fetch timed out")) {
    const stageMatch = /timed out during ([^\n]+)/.exec(msg);
    return {
      category: "network-timeout",
      signature: `net-timeout:${stageMatch ? stageMatch[1].trim() : "unknown"}`,
    };
  }
  if (msg.includes("document fetch failed:") || msg.includes("tls") || msg.includes("certificate")) {
    const detail = msg.replace(/^document fetch failed:\s*/, "").slice(0, 80);
    return { category: "network-transport", signature: `transport:${detail}` };
  }
  if (msg.includes("unsupported layout")) {
    const sig = msg.replace(/^layout failed:\s*/, "").slice(0, 90);
    return { category: "layout-unsupported", signature: sig };
  }
  if (msg.includes("layout failed:")) {
    return { category: "layout-error", signature: msg.slice(0, 90) };
  }
  if (msg.includes("paint failed:") || msg.includes("raster")) {
    return { category: "paint-or-raster-error", signature: msg.slice(0, 90) };
  }
  if (msg.includes("style") || msg.includes("css")) {
    return { category: "style-error", signature: msg.slice(0, 90) };
  }
  if (msg.includes("html") || msg.includes("dom")) {
    return { category: "html-dom-error", signature: msg.slice(0, 90) };
  }
  if (msg.includes("png") || msg.includes("encode")) {
    return { category: "encode-error", signature: msg.slice(0, 90) };
  }
  return { category: "render-error", signature: msg.slice(0, 90) };
}

export async function runAuxRender(
  binaryPath: string,
  url: string,
  width: number,
  height: number,
  screenshotPath: string,
  reportPath: string,
  timeoutMs: number,
): Promise<AuxRunResult> {
  const started = Date.now();
  const useProbe = supportsProbeInteractions(binaryPath);
  const args = [
    "render",
    url,
    screenshotPath,
    "--width",
    String(width),
    "--height",
    String(height),
    "--report",
    reportPath,
  ];
  if (useProbe) args.push("--probe-interactions");
  const reproCommand = `ae-shell-headless render ${url} out.png --width ${width} --height ${height} --report report.json${useProbe ? " --probe-interactions" : ""}`;

  return await new Promise<AuxRunResult>((resolveRun) => {
    const child = spawn(binaryPath, args, { stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let settled = false;

    const timer = setTimeout(() => {
      timedOut = true;
      child.kill("SIGKILL");
    }, timeoutMs);

    child.stdout.on("data", (chunk: Buffer) => {
      if (stdout.length < 16_384) stdout += chunk.toString("utf8");
    });
    child.stderr.on("data", (chunk: Buffer) => {
      if (stderr.length < 32_768) stderr += chunk.toString("utf8");
    });

    child.once("error", (err) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolveRun({
        ok: false,
        exitCode: null,
        signal: null,
        timedOut: false,
        crashed: true,
        elapsedMs: Date.now() - started,
        stderr: err.message,
        stdout,
        failureCategory: "spawn-error",
        failureSignature: err.message.slice(0, 90),
        reproCommand,
        screenshotPath,
        reportPath,
        telemetry: null,
      });
    });

    child.once("close", (exitCode, signal) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      const elapsedMs = Date.now() - started;
      const telemetry = parseAuxReport(reportPath);
      const crashed = signal !== null && !timedOut;
      const ok = !timedOut && !crashed && exitCode === 0 && existsSync(screenshotPath) && telemetry !== null && !telemetry.error;
      const errSource = telemetry?.error || stderr.trim();
      const classified = ok
        ? { category: "none", signature: "" }
        : classifyAuxError(errSource, timedOut, signal);

      resolveRun({
        ok,
        exitCode,
        signal,
        timedOut,
        crashed,
        elapsedMs,
        stderr: stderr.trim(),
        stdout: stdout.trim(),
        failureCategory: classified.category,
        failureSignature: classified.signature,
        reproCommand,
        screenshotPath,
        reportPath,
        telemetry,
      });
    });
  });
}
