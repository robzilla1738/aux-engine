// Shared W3C WebDriver Classic client for paired comparisons (ROADMAP §9.1 item 3).
//
// One client drives BOTH pinned Chrome (via pinned chromedriver with default
// flags and a fresh profile) and Aux Engine (`ae-shell-headless webdriver`).

import { spawn, type ChildProcess } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { arch, platform, tmpdir } from "node:os";
import { join } from "node:path";

import {
  asNumber,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
  type JsonObject,
  type JsonValue,
} from "../../compat/json-schema.ts";
import { sha256File } from "../../evidence/receipt.ts";

export type EngineKind = "chrome" | "aux";

export interface DriverLocation {
  path: string;
  version: string | null;
  sha256: string;
}

export interface ManagedWebDriver {
  kind: EngineKind;
  baseUrl: string;
  flags: string[];
  binaryPath: string;
  binarySha256: string;
  stop: () => Promise<void>;
}

export interface PageMeasurement {
  ok: boolean;
  loadMs: number | null;
  firstPaintMs: number | null;
  wallMs: number;
  error: string | null;
}

export const CHROME_DEFAULT_HEADLESS_FLAGS = ["--headless=new"];

export function findFreePort(): Promise<number> {
  return new Promise((resolvePort, rejectPort) => {
    const srv = createServer();
    srv.on("error", rejectPort);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (addr === null || !("port" in addr)) {
        srv.close();
        rejectPort(new Error("failed to allocate free TCP port"));
        return;
      }
      const port = addr.port;
      srv.close((err) => {
        if (err) rejectPort(err);
        else resolvePort(port);
      });
    });
  });
}

function cftPlatformKey(): string {
  const os = platform();
  const cpu = arch();
  if (os === "darwin" && cpu === "arm64") return "mac-arm64";
  if (os === "linux" && cpu === "x64") return "linux64";
  if (os === "linux" && cpu === "arm64") return "linux-arm64";
  return `${os}-${cpu}`;
}

function readPinVersion(repoRoot: string, section: string): string {
  const pinsPath = join(repoRoot, "corpus-pins.toml");
  const pinsText = readFileSync(pinsPath, "utf8");
  let inSection = false;
  for (const raw of pinsText.split("\n")) {
    const line = raw.trim();
    if (line.startsWith("[")) {
      inSection = line === `[${section}]`;
      continue;
    }
    if (!inSection || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const k = line.slice(0, eq).trim();
    const v = line.slice(eq + 1).trim().replace(/^"|"$/g, "");
    if (k === "version") return v;
  }
  throw new Error(`missing [${section}] version in corpus-pins.toml`);
}

export function resolvePinnedChrome(
  repoRoot: string,
  corporaRoot: string,
  overridePath?: string,
): DriverLocation {
  if (overridePath) {
    if (!existsSync(overridePath)) {
      throw new Error(`chrome binary override not found: ${overridePath}`);
    }
    return {
      path: overridePath,
      version: null,
      sha256: sha256File(overridePath),
    };
  }
  const version = readPinVersion(repoRoot, "oracle.chrome-for-testing");
  const key = cftPlatformKey();
  const rel =
    key === "mac-arm64"
      ? join(
          "chrome-mac-arm64",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        )
      : join(`chrome-${key}`, "chrome");
  const candidate = join(corporaRoot, "oracles", "chrome-for-testing", version, rel);
  if (!existsSync(candidate)) {
    throw new Error(`pinned chrome-for-testing missing at ${candidate}`);
  }
  return {
    path: candidate,
    version,
    sha256: sha256File(candidate),
  };
}

export function resolvePinnedChromedriver(
  repoRoot: string,
  corporaRoot: string,
  overridePath?: string,
): DriverLocation {
  if (overridePath) {
    if (!existsSync(overridePath)) {
      throw new Error(`chromedriver override not found: ${overridePath}`);
    }
    return {
      path: overridePath,
      version: null,
      sha256: sha256File(overridePath),
    };
  }
  const version = readPinVersion(repoRoot, "oracle.chromedriver");
  const key = cftPlatformKey();
  const candidate = join(
    corporaRoot,
    "oracles",
    "chromedriver",
    version,
    `chromedriver-${key}`,
    "chromedriver",
  );
  if (!existsSync(candidate)) {
    throw new Error(`pinned chromedriver missing at ${candidate}`);
  }
  return {
    path: candidate,
    version,
    sha256: sha256File(candidate),
  };
}

async function waitForStatus(baseUrl: string, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      // oxlint-disable-next-line eslint/no-await-in-loop -- sequential readiness poll
      const resp = await fetch(`${baseUrl}/status`, {
        signal: AbortSignal.timeout(1500),
      });
      if (resp.ok) {
        // oxlint-disable-next-line eslint/no-await-in-loop -- sequential readiness poll
        const text = await resp.text();
        const root = asObject(parseJsonValue(text, "wd.status"), "wd.status");
        const val = root.value ? asObject(root.value, "wd.status.value") : root;
        if (val.ready === undefined || val.ready === true) {
          return;
        }
      }
    } catch {
      // Server still starting.
    }
    // oxlint-disable-next-line eslint/no-await-in-loop -- backoff between readiness polls
    await new Promise((r) => setTimeout(r, 80));
  }
  throw new Error(`WebDriver server at ${baseUrl} did not become ready within ${timeoutMs}ms`);
}

function stopChild(child: ChildProcess): Promise<void> {
  return new Promise((resolveStop) => {
    if (child.exitCode !== null || child.killed) {
      resolveStop();
      return;
    }
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      resolveStop();
    }, 3000);
    child.once("exit", () => {
      clearTimeout(timer);
      resolveStop();
    });
    child.kill("SIGTERM");
  });
}

export async function startWebDriverServer(
  kind: EngineKind,
  binaryPath: string,
  timeoutMs: number,
): Promise<ManagedWebDriver> {
  const port = await findFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const args =
    kind === "chrome"
      ? [`--port=${port}`, "--allowed-origins=*"]
      : ["webdriver", "--host", "127.0.0.1", "--port", String(port)];
  const child = spawn(binaryPath, args, {
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stderrTail = "";
  child.stderr?.on("data", (chunk: Buffer) => {
    stderrTail = (stderrTail + chunk.toString("utf8")).slice(-2048);
  });
  try {
    await waitForStatus(baseUrl, timeoutMs);
  } catch (err) {
    await stopChild(child);
    throw new Error(`${String(err)}${stderrTail ? `\nstderr: ${stderrTail}` : ""}`, {
      cause: err,
    });
  }
  return {
    kind,
    baseUrl,
    flags: args,
    binaryPath,
    binarySha256: sha256File(binaryPath),
    stop: () => stopChild(child),
  };
}

function unwrapValue(rawText: string, label: string): JsonValue {
  const root = asObject(parseJsonValue(rawText, label), label);
  return root.value === undefined ? root : root.value;
}

export class WebDriverClient {
  private readonly baseUrl: string;
  private readonly timeoutMs: number;
  private sessionId: string | null = null;
  private profileDir: string | null = null;

  constructor(baseUrl: string, timeoutMs = 15_000) {
    this.baseUrl = baseUrl;
    this.timeoutMs = timeoutMs;
  }

  private async request(
    method: "GET" | "POST" | "DELETE",
    path: string,
    body?: JsonObject,
  ): Promise<JsonValue> {
    const init: RequestInit = {
      method,
      signal: AbortSignal.timeout(this.timeoutMs),
    };
    if (body !== undefined && method !== "GET") {
      init.headers = { "content-type": "application/json" };
      init.body = JSON.stringify(body);
    }
    const resp = await fetch(`${this.baseUrl}${path}`, init);
    const text = await resp.text();
    if (!resp.ok) {
      let message = `${method} ${path} failed with HTTP ${resp.status}`;
      try {
        const val = asObject(unwrapValue(text, "wd.error"), "wd.error");
        const detail = optionalString(val, "message", "");
        if (detail) message = `${message}: ${detail}`;
      } catch {
        if (text.trim()) message = `${message}: ${text.trim().slice(0, 200)}`;
      }
      throw new Error(message);
    }
    return unwrapValue(text, `wd.${path}`);
  }

  async openSession(
    kind: EngineKind,
    chromeBinaryPath?: string,
    headless = true,
  ): Promise<string[]> {
    const usedFlags: string[] = [];
    let capabilities: JsonObject = { alwaysMatch: {} };
    if (kind === "chrome") {
      this.profileDir = mkdtempSync(join(tmpdir(), "aux-compare-chrome-"));
      const args = [`--user-data-dir=${this.profileDir}`];
      if (headless) {
        args.push(...CHROME_DEFAULT_HEADLESS_FLAGS);
      }
      usedFlags.push(...args);
      const chromeOpts: JsonObject = { args };
      if (chromeBinaryPath) {
        chromeOpts.binary = chromeBinaryPath;
      }
      capabilities = {
        capabilities: {
          alwaysMatch: {
            browserName: "chrome",
            "goog:chromeOptions": chromeOpts,
          },
        },
      };
    } else {
      capabilities = {
        capabilities: {
          alwaysMatch: {
            browserName: "aux",
          },
        },
      };
    }
    const value = asObject(
      await this.request("POST", "/session", capabilities),
      "wd.session",
    );
    this.sessionId = asString(value.sessionId, "wd.session.sessionId");
    return usedFlags;
  }

  async navigate(url: string): Promise<void> {
    const sid = this.requireSession();
    await this.request("POST", `/session/${sid}/url`, { url });
  }

  async executeScript(script: string, args: JsonValue[] = []): Promise<JsonValue> {
    const sid = this.requireSession();
    return this.request("POST", `/session/${sid}/execute/sync`, { script, args });
  }

  async measurePage(url: string, injectSleepMs = 0): Promise<PageMeasurement> {
    const start = performance.now();
    try {
      await this.navigate(url);
      if (injectSleepMs > 0) {
        await new Promise((r) => setTimeout(r, injectSleepMs));
      }
      const wallMs = performance.now() - start;
      let loadMs: number | null = null;
      let firstPaintMs: number | null = null;
      try {
        const timingRaw = await this.executeScript(
          "var nav = (typeof performance !== 'undefined' && performance.getEntriesByType) ? performance.getEntriesByType('navigation') : [];" +
            "var paints = (typeof performance !== 'undefined' && performance.getEntriesByType) ? performance.getEntriesByType('paint') : [];" +
            "var fp = null; for (var i = 0; i < paints.length; i++) { if (paints[i].name === 'first-paint') fp = paints[i].startTime; }" +
            "return { loadMs: (nav.length > 0 && nav[0].loadEventEnd > 0) ? nav[0].loadEventEnd : null, firstPaintMs: fp };",
        );
        if (timingRaw !== null && !Array.isArray(timingRaw)) {
          const obj = asObject(timingRaw, "wd.timing");
          if (obj.loadMs !== null && obj.loadMs !== undefined) {
            const parsed = asNumber(obj.loadMs, "wd.timing.loadMs");
            if (Number.isFinite(parsed) && parsed > 0) loadMs = parsed;
          }
          if (obj.firstPaintMs !== null && obj.firstPaintMs !== undefined) {
            const parsed = asNumber(obj.firstPaintMs, "wd.timing.firstPaintMs");
            if (Number.isFinite(parsed) && parsed > 0) firstPaintMs = parsed;
          }
        }
      } catch {
        // Missing Performance entries remain null per ROADMAP §9.3 rule 10.
      }
      return {
        ok: true,
        loadMs,
        firstPaintMs,
        wallMs,
        error: null,
      };
    } catch (err) {
      return {
        ok: false,
        loadMs: null,
        firstPaintMs: null,
        wallMs: performance.now() - start,
        error: String(err),
      };
    }
  }

  async close(): Promise<void> {
    if (this.sessionId) {
      const sid = this.sessionId;
      this.sessionId = null;
      try {
        await this.request("DELETE", `/session/${sid}`);
      } catch {
        // Best-effort teardown.
      }
    }
    if (this.profileDir) {
      const dir = this.profileDir;
      this.profileDir = null;
      try {
        rmSync(dir, { recursive: true, force: true });
      } catch {
        // Best-effort temp profile cleanup.
      }
    }
  }

  private requireSession(): string {
    if (!this.sessionId) throw new Error("WebDriver session is not open");
    return this.sessionId;
  }
}
