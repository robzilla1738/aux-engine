// Minimal Chrome DevTools Protocol driver for the deterministic 300-page
// replay comparison. It navigates one tab through the recorded corpus and
// returns Chrome's own paint/LCP/navigation timings; it never synthesizes a
// number when Chrome is unavailable or a page fails.

import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import {
  asNumber,
  asObject,
  asString,
  optionalString,
  parseJsonValue,
  type JsonObject,
} from "../compat/json-schema.ts";

export interface ChromeLocation {
  binaryPath: string;
  version: string;
  source: string;
}

export interface ChromePageTiming {
  ok: boolean;
  error: string;
  firstPaintMs: number | null;
  lcpMs: number | null;
  lcpSizePx2: number | null;
  loadMs: number | null;
}

interface PendingCall {
  resolve: (result: JsonObject) => void;
  reject: (error: Error) => void;
}

class CdpConnection {
  private readonly socket: WebSocket;
  private readonly pending = new Map<number, PendingCall>();
  private readonly listeners = new Map<string, Array<(params: JsonObject) => void>>();
  private nextId = 1;
  private open = true;

  private constructor(socket: WebSocket) {
    this.socket = socket;
    socket.addEventListener("close", () => this.disconnect("CDP session disconnected"));
    socket.addEventListener("error", () => this.disconnect("CDP session error"));
    socket.addEventListener("message", (event) => {
      const raw = String(event.data);
      const parsed = asObject(parseJsonValue(raw, "cdp-message"), "cdp-message");
      const idValue = parsed.id;
      if (idValue !== undefined && idValue !== null) {
        const id = asNumber(idValue, "cdp.id");
        const entry = this.pending.get(id);
        if (!entry) return;
        this.pending.delete(id);
        if (parsed.error !== undefined && parsed.error !== null) {
          const error = asObject(parsed.error, "cdp.error");
          entry.reject(new Error(optionalString(error, "message", "CDP call failed")));
        } else {
          entry.resolve(parsed.result ? asObject(parsed.result, "cdp.result") : {});
        }
        return;
      }
      const methodValue = parsed.method;
      if (methodValue !== undefined && methodValue !== null) {
        const method = asString(methodValue, "cdp.method");
        const params = parsed.params ? asObject(parsed.params, "cdp.params") : {};
        const handlers = this.listeners.get(method);
        if (handlers) {
          for (const handler of handlers) handler(params);
        }
      }
    });
  }

  static connect(wsUrl: string): Promise<CdpConnection> {
    return new Promise((resolveConn, rejectConn) => {
      const socket = new WebSocket(wsUrl);
      const timer = setTimeout(() => {
        socket.close();
        rejectConn(new Error(`timed out connecting to ${wsUrl}`));
      }, 15_000);
      socket.addEventListener("open", () => {
        clearTimeout(timer);
        resolveConn(new CdpConnection(socket));
      });
      socket.addEventListener("error", () => {
        clearTimeout(timer);
        rejectConn(new Error(`WebSocket error connecting to ${wsUrl}`));
      });
    });
  }

  once(method: string, handler: (params: JsonObject) => void): void {
    const wrapped = (params: JsonObject): void => {
      const list = this.listeners.get(method);
      if (list) {
        const index = list.indexOf(wrapped);
        if (index >= 0) list.splice(index, 1);
      }
      handler(params);
    };
    const list = this.listeners.get(method) ?? [];
    list.push(wrapped);
    this.listeners.set(method, list);
  }

  call(method: string, params: JsonObject, timeoutMs = 15_000): Promise<JsonObject> {
    if (!this.open) return Promise.reject(new Error("CDP session disconnected"));
    const id = this.nextId++;
    return new Promise((resolveCall, rejectCall) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectCall(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (result) => {
          clearTimeout(timer);
          resolveCall(result);
        },
        reject: (error) => {
          clearTimeout(timer);
          rejectCall(error);
        },
      });
      try {
        this.socket.send(JSON.stringify({ id, method, params }));
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(id);
        rejectCall(error instanceof Error ? error : new Error("CDP send failed"));
      }
    });
  }

  close(): void {
    this.open = false;
    for (const entry of this.pending.values()) {
      entry.reject(new Error("CDP session closed"));
    }
    this.pending.clear();
    try {
      this.socket.close();
    } catch {
      // Socket already closed.
    }
  }

  isOpen(): boolean {
    return this.open && this.socket.readyState === WebSocket.OPEN;
  }

  private disconnect(reason: string): void {
    if (!this.open) return;
    this.open = false;
    for (const entry of this.pending.values()) {
      entry.reject(new Error(reason));
    }
    this.pending.clear();
  }
}

const LCP_OBSERVER_SCRIPT = `(() => {
  window.__aeLcpMs = null;
  window.__aeLcpSize = null;
  try {
    new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        window.__aeLcpMs = entry.startTime;
        window.__aeLcpSize = entry.size;
      }
    }).observe({ type: "largest-contentful-paint", buffered: true });
  } catch (_) {}
})();`;

const READ_TIMING_SCRIPT = `new Promise((resolve) => {
  const deadline = performance.now() + 500;
  const read = () => {
    const paints = performance.getEntriesByType("paint");
    const first = paints.find((entry) => entry.name === "first-paint")
      || paints.find((entry) => entry.name === "first-contentful-paint");
    const lcp = typeof window.__aeLcpMs === "number" ? window.__aeLcpMs : null;
    const nav = performance.getEntriesByType("navigation")[0];
    const result = {
      firstPaintMs: first ? first.startTime : null,
      lcpMs: lcp,
      lcpSizePx2: typeof window.__aeLcpSize === "number" ? window.__aeLcpSize : null,
      loadMs: nav && nav.loadEventEnd > 0 ? nav.loadEventEnd : null
    };
    if ((result.firstPaintMs !== null && result.lcpMs !== null) || performance.now() >= deadline) {
      resolve(JSON.stringify(result));
      return;
    }
    setTimeout(read, 10);
  };
  setTimeout(read, 25);
})`;

export function resolveChromeBinary(repoRoot: string): ChromeLocation | null {
  const candidates: Array<{ path: string; source: string }> = [];
  if (process.env.AE_CHROME_BIN) {
    candidates.push({ path: resolve(process.env.AE_CHROME_BIN), source: "AE_CHROME_BIN" });
  }
  let pinnedVersion = "";
  try {
    const pins = readFileSync(join(repoRoot, "corpus-pins.toml"), "utf8");
    pinnedVersion = /^\[oracle\.chrome-for-testing\][^[]*?^version = "([\d.]+)"/m.exec(pins)?.[1] ?? "";
  } catch {
    // corpus-pins.toml is optional for ad-hoc runs.
  }
  if (pinnedVersion) {
    const relPath = (base: string): string =>
      process.platform === "darwin"
        ? join(
            base,
            "oracles/chrome-for-testing",
            pinnedVersion,
            "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
          )
        : join(
            base,
            "oracles/chrome-for-testing",
            pinnedVersion,
            "chrome-linux64/chrome",
          );
    const corporaRoots: string[] = [];
    if (process.env.AUX_CORPORA_ROOT) corporaRoots.push(resolve(process.env.AUX_CORPORA_ROOT));
    corporaRoots.push(join(repoRoot, ".corpora"));
    try {
      const common = execFileSync("git", ["rev-parse", "--git-common-dir"], {
        cwd: repoRoot,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
      if (common) corporaRoots.push(join(dirname(resolve(repoRoot, common)), ".corpora"));
    } catch {
      // Non-git checkout: skip common-dir candidate.
    }
    for (const root of corporaRoots) {
      candidates.push({ path: relPath(root), source: "pinned chrome-for-testing" });
    }
  }
  const systemCandidates =
    process.platform === "darwin"
      ? [
          "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
          "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
      : ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"];
  for (const candidate of systemCandidates) {
    candidates.push({ path: candidate, source: "system chrome" });
  }
  for (const candidate of candidates) {
    if (!existsSync(candidate.path)) continue;
    let version = "unknown";
    try {
      version = execFileSync(candidate.path, ["--version"], {
        encoding: "utf8",
        timeout: 10_000,
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
    } catch {
      // Record the version as unknown only when --version fails.
    }
    return { binaryPath: candidate.path, version, source: candidate.source };
  }
  return null;
}

export class ReplayChrome {
  private readonly binaryPath: string;
  private readonly profileDir: string;
  private child: ChildProcessWithoutNullStreams | null = null;
  private browser: CdpConnection | null = null;
  private page: CdpConnection | null = null;
  private targetId = "";

  constructor(binaryPath: string, profileDir: string) {
    this.binaryPath = binaryPath;
    this.profileDir = profileDir;
  }

  async start(): Promise<void> {
    rmSync(this.profileDir, { recursive: true, force: true });
    const args = [
      "--headless=new",
      "--disable-gpu",
      "--hide-scrollbars",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-networking",
      "--disable-component-update",
      "--disable-sync",
      "--metrics-recording-only",
      "--mute-audio",
      "--remote-debugging-port=0",
      `--user-data-dir=${this.profileDir}`,
      "about:blank",
    ];
    const child = spawn(this.binaryPath, args, { stdio: ["pipe", "pipe", "pipe"] });
    this.child = child;
    let stderrLog = "";
    const wsUrl = await new Promise<string>((resolveWs, rejectWs) => {
      const timer = setTimeout(() => {
        rejectWs(new Error(`Chrome did not expose DevTools: ${stderrLog.slice(0, 300)}`));
      }, 20_000);
      child.stderr.on("data", (chunk: Buffer) => {
        stderrLog += chunk.toString("utf8");
        const match = /DevTools listening on (ws:\/\/[^\s]+)/.exec(stderrLog);
        if (match) {
          clearTimeout(timer);
          resolveWs(match[1]);
        }
      });
      child.once("exit", (code, signal) => {
        clearTimeout(timer);
        rejectWs(
          new Error(
            `Chrome exited early (code=${String(code)}, signal=${String(signal)}): ${stderrLog.slice(0, 300)}`,
          ),
        );
      });
    });
    this.browser = await CdpConnection.connect(wsUrl);
    const created = await this.browser.call("Target.createTarget", { url: "about:blank" });
    this.targetId = asString(created.targetId, "targetId");
    const pageWs = `${wsUrl.replace(/\/devtools\/browser\/.*$/, "")}/devtools/page/${this.targetId}`;
    this.page = await CdpConnection.connect(pageWs);
    await this.page.call("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 800,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await this.page.call("Page.enable", {});
    await this.page.call("Runtime.enable", {});
    await this.page.call("Network.enable", {});
    await this.page.call("Page.addScriptToEvaluateOnNewDocument", {
      source: LCP_OBSERVER_SCRIPT,
    });
    // A background headless target suppresses paint-timing entries; activate
    // the measured tab before any navigation.
    await this.page.call("Page.bringToFront", {});
  }

  async measure(url: string, timeoutMs: number): Promise<ChromePageTiming> {
    const page = this.page;
    if (!page || !page.isOpen()) {
      return { ok: false, error: "Chrome page session is not connected", firstPaintMs: null, lcpMs: null, lcpSizePx2: null, loadMs: null };
    }
    try {
      await page.call("Page.bringToFront", {});
      let loadResolve: ((loaded: boolean) => void) | null = null;
      const load = new Promise<boolean>((resolveLoadPromise) => {
        loadResolve = resolveLoadPromise;
      });
      let timer: ReturnType<typeof setTimeout> | null = setTimeout(() => {
        if (loadResolve) loadResolve(false);
      }, timeoutMs);
      page.once("Page.loadEventFired", () => {
        if (timer !== null) {
          clearTimeout(timer);
          timer = null;
        }
        if (loadResolve) loadResolve(true);
      });
      const nav = await page.call("Page.navigate", { url }, timeoutMs);
      const errorText = nav.errorText;
      if (errorText !== undefined && errorText !== null) {
        if (timer !== null) clearTimeout(timer);
        return { ok: false, error: asString(errorText, "errorText"), firstPaintMs: null, lcpMs: null, lcpSizePx2: null, loadMs: null };
      }
      const loaded = await load;
      if (!loaded) {
        return { ok: false, error: `load timeout after ${timeoutMs}ms`, firstPaintMs: null, lcpMs: null, lcpSizePx2: null, loadMs: null };
      }
      const evaluated = await page.call(
        "Runtime.evaluate",
        { expression: READ_TIMING_SCRIPT, awaitPromise: true, returnByValue: true },
        8_000,
      );
      const evalResult = evaluated.result ? asObject(evaluated.result, "eval.result") : {};
      const raw = asString(evalResult.value, "timing.value");
      const timing = asObject(parseJsonValue(raw, "timing"), "timing");
      const numberOrNull = (key: string): number | null => {
        const value = timing[key];
        if (value === undefined || value === null) return null;
        return asNumber(value, key);
      };
      return {
        ok: true,
        error: "",
        firstPaintMs: numberOrNull("firstPaintMs"),
        lcpMs: numberOrNull("lcpMs"),
        lcpSizePx2: numberOrNull("lcpSizePx2"),
        loadMs: numberOrNull("loadMs"),
      };
    } catch (error) {
      return {
        ok: false,
        error: error instanceof Error ? error.message : "Chrome measurement failed",
        firstPaintMs: null,
        lcpMs: null,
        lcpSizePx2: null,
        loadMs: null,
      };
    }
  }

  async stop(): Promise<void> {
    if (this.page) {
      this.page.close();
      this.page = null;
    }
    if (this.browser) {
      if (this.targetId) {
        try {
          await this.browser.call("Target.closeTarget", { targetId: this.targetId }, 2_000);
        } catch {
          // Target may already be gone.
        }
      }
      this.browser.close();
      this.browser = null;
    }
    if (this.child) {
      const child = this.child;
      this.child = null;
      child.kill("SIGKILL");
      await new Promise<void>((done) => {
        child.once("exit", () => done());
        setTimeout(done, 1_500);
      });
    }
    rmSync(this.profileDir, { recursive: true, force: true });
  }
}
