// Chrome for Testing CDP differential oracle driver.
// Captures screenshots, HTTP status, final URL, failed subresources, JS exceptions,
// visible text, layout landmarks, and safe read-only interaction probes.

import { execFileSync, spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

import {
  asBoolean,
  asNumber,
  asObject,
  asString,
  optionalNumber,
  optionalString,
  parseJsonValue,
  type JsonObject,
  type JsonValue,
} from "./json-schema.ts";

export interface LandmarkBox {
  tag: string;
  x: number;
  y: number;
  w: number;
  h: number;
  textLength: number;
}

export interface FailedSubresource {
  url: string;
  resourceType: string;
  reason: string;
  status: number;
}

export interface ChromePageCapture {
  ok: boolean;
  error: string;
  elapsedMs: number;
  requestedUrl: string;
  finalUrl: string;
  httpStatus: number;
  contentType: string;
  redirectCount: number;
  title: string;
  visibleTextSample: string;
  visibleTextLength: number;
  wordCount: number;
  htmlLength: number;
  imgTotal: number;
  imgLoaded: number;
  imgBroken: number;
  svgCount: number;
  canvasCount: number;
  iframeCount: number;
  stylesheetCount: number;
  linkCount: number;
  inputCount: number;
  buttonCount: number;
  scrollWidth: number;
  scrollHeight: number;
  horizontalOverflowPx: number;
  challengeDetected: boolean;
  challengeKind: string;
  authWallDetected: boolean;
  consentOverlayDetected: boolean;
  interactiveLinksCount: number;
  interactiveControlsCount: number;
  scrollableY: boolean;
  chromeScrollTested: boolean;
  chromeScrollWorked: boolean;
  chromeFocusTested: boolean;
  chromeFocusWorked: boolean;
  jsExceptions: string[];
  consoleErrors: string[];
  failedResources: FailedSubresource[];
  landmarks: LandmarkBox[];
  screenshotPath: string;
}

interface PendingRpc {
  resolve: (result: JsonObject) => void;
  reject: (err: Error) => void;
}

export interface ChromeBinaryLocation {
  version: string;
  binaryPath: string;
}

// The page-side halves of a journey, shared by every runner that judges one, so
// that all of them judge it the same way.

/** Reads the value of the field a text journey typed into. */
export const TYPED_VALUE_EXPRESSION = `(() => {
  const el = document.querySelector("[data-aux-journey-target='1']") || document.activeElement;
  const val = el && "value" in el ? String(el.value ?? "") : (el ? el.textContent || "" : "");
  return {
    value: val,
    activeMatches: el === document.activeElement,
    finalUrl: location.href
  };
})()`;

/** Finds, scrolls to and focuses the first usable text field; answers where it is. */
export function locateInputExpression(selector: string, textLength: number): string {
  return `(() => {
  const sel = ${JSON.stringify(selector)};
  const minLen = ${textLength};
  const nodes = Array.from(document.querySelectorAll(sel));
  const target = nodes.find((el) => {
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    const ml = typeof el.maxLength === "number" ? el.maxLength : -1;
    const lenOk = ml < 0 || ml >= minLen;
    return r.width > 8 && r.height > 8 && st.visibility !== "hidden" && st.display !== "none" && st.opacity !== "0" && !el.disabled && !el.readOnly && lenOk;
  });
  if (!target) return { found: false };
  target.scrollIntoView({ block: "center", inline: "center" });
  target.focus();
  const rect = target.getBoundingClientRect();
  target.setAttribute("data-aux-journey-target", "1");
  return {
    found: true,
    x: Math.max(1, Math.min(window.innerWidth - 1, Math.round(rect.x + rect.width / 2))),
    y: Math.max(1, Math.min(window.innerHeight - 1, Math.round(rect.y + rect.height / 2))),
    tag: target.tagName.toLowerCase(),
    initialValue: String(target.value ?? "")
  };
})()`;
}

/** Picks the first visible, safe same-origin link; answers where to click it. */
export function pickLinkExpression(selector: string, allowedOrigins: readonly string[]): string {
  return `(() => {
  const allowed = new Set(${JSON.stringify(allowedOrigins)});
  const current = new URL(location.href);
  const blockedPattern = /(login|signin|sign-in|signup|sign-up|logout|signout|auth|oauth|cart|checkout|delete|account|createaccount|special:|returnto=)/i;
  const binaryExt = /\\.(pdf|zip|dmg|tar|gz|png|jpg|jpeg|svg|mp4|xml|rss)$/i;
  const links = Array.from(document.querySelectorAll(${JSON.stringify(selector)}));
  for (const a of links) {
    const rawHref = a.getAttribute("href") || "";
    if (!rawHref || rawHref.startsWith("#") || rawHref.startsWith("javascript:") || rawHref.startsWith("mailto:") || rawHref.startsWith("tel:")) continue;
    if ((a.getAttribute("target") || "").toLowerCase() === "_blank") continue;
    let resolved;
    try { resolved = new URL(rawHref, location.href); } catch { continue; }
    if (!allowed.has(resolved.origin)) continue;
    if (resolved.pathname === current.pathname && resolved.search === current.search) continue;
    if (binaryExt.test(resolved.pathname)) continue;
    if (blockedPattern.test(resolved.pathname + resolved.search)) continue;
    const r = a.getBoundingClientRect();
    const st = getComputedStyle(a);
    if (r.width < 12 || r.height < 10 || st.visibility === "hidden" || st.display === "none" || st.opacity === "0") continue;
    a.scrollIntoView({ behavior: "instant", block: "center", inline: "center" });
    const rect = a.getBoundingClientRect();
    if (rect.width < 12 || rect.height < 10) continue;
    const cx = Math.max(1, Math.min(window.innerWidth - 1, Math.round(rect.x + rect.width / 2)));
    const cy = Math.max(1, Math.min(window.innerHeight - 1, Math.round(rect.y + rect.height / 2)));
    const hit = document.elementFromPoint(cx, cy);
    if (!hit || (hit !== a && !a.contains(hit))) continue;
    return {
      found: true,
      href: resolved.href,
      text: (a.innerText || a.textContent || "").trim().slice(0, 60),
      x: cx,
      y: cy
    };
  }
  return { found: false };
})()`;
}

/** Focuses the first usable control after a scroll; answers the scroll position. */
export function focusAfterScrollExpression(selector: string): string {
  return `(() => {
  const nodes = Array.from(document.querySelectorAll(${JSON.stringify(selector)}));
  const target = nodes.find((el) => {
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 4 && r.height > 4 && st.visibility !== "hidden" && st.display !== "none" && !el.disabled;
  });
  let focused = false;
  let tag = "";
  if (target && "focus" in target) {
    target.focus();
    focused = document.activeElement === target;
    tag = target.tagName.toLowerCase();
  }
  return { scrollY: window.scrollY, focused, tag, finalUrl: location.href };
})()`;
}

export type JourneyInputKind = "text-input" | "navigate-same-origin-link" | "scroll-and-focus";
export type JourneyPostconditionKind =
  | "input-value-updated"
  | "same-origin-navigation"
  | "viewport-or-focus-changed";

export interface PinnedJourneyRequest {
  initialUrl: string;
  width: number;
  height: number;
  allowedOrigins: string[];
  precondition: {
    httpStatusMin: number;
    httpStatusMax: number;
    rejectChallengeOrAuthWall: boolean;
    minVisibleWords: number;
    requiredSelector: string;
  };
  input: {
    kind: JourneyInputKind;
    selector: string;
    textValue?: string;
    scrollDeltaY?: number;
  };
  postcondition: {
    kind: JourneyPostconditionKind;
    mustStayInAllowedOrigins: boolean;
    expectedTextFragment?: string;
    minDestinationWords?: number;
    minScrollDeltaPx?: number;
  };
  timeoutMs: number;
  beforeScreenshotPath?: string;
  afterScreenshotPath?: string;
}

export interface PinnedJourneyExecution {
  status: "passed" | "failed" | "blocked-external";
  reason: string;
  initialUrl: string;
  loadedUrl: string;
  finalUrl: string;
  httpStatus: number;
  originAllowed: boolean;
  challengeOrAuthWall: boolean;
  challengeKind: string;
  preconditionMet: boolean;
  preconditionDetail: string;
  inputApplied: boolean;
  inputDetail: string;
  postconditionMet: boolean;
  postconditionDetail: string;
  jsExceptionsBefore: number;
  jsExceptionsAfter: number;
  resetCompleted: boolean;
  elapsedMs: number;
}

export function resolveChromeForTestingBinary(repoRoot: string): ChromeBinaryLocation {
  const pins = readFileSync(join(repoRoot, "corpus-pins.toml"), "utf8");
  const version = /^\[oracle\.chrome-for-testing\][^[]*?^version = "([\d.]+)"/m.exec(pins)?.[1];
  if (!version) {
    throw new Error("Missing [oracle.chrome-for-testing] version in corpus-pins.toml");
  }
  const relPath =
    process.platform === "darwin"
      ? join(
          ".corpora/oracles/chrome-for-testing",
          version,
          "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        )
      : join(".corpora/oracles/chrome-for-testing", version, "chrome-linux64/chrome");

  const candidates: string[] = [];
  if (process.env.AUX_CORPORA_ROOT) {
    candidates.push(
      join(
        resolve(process.env.AUX_CORPORA_ROOT),
        relPath.replace(/^\.corpora\/?/, ""),
      ),
    );
  }
  candidates.push(join(repoRoot, relPath), resolve(repoRoot, "../..", relPath));
  try {
    const commonDir = execFileSync("git", ["rev-parse", "--git-common-dir"], {
      cwd: repoRoot,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    if (commonDir) {
      candidates.push(join(dirname(resolve(repoRoot, commonDir)), relPath));
    }
  } catch {
    // Non-git invocations fall back to explicit candidate paths above.
  }
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return { version, binaryPath: candidate };
    }
  }
  throw new Error(
    `Chrome for Testing ${version} not found (checked ${candidates.join(", ")}). Run tools/ci/provision-corpora.ts.`,
  );
}

export function isCdpTransportError(message: string): boolean {
  const lower = message.toLowerCase();
  return (
    lower.includes("cdp session disconnected") ||
    lower.includes("cdp session closed") ||
    lower.includes("websocket") ||
    lower.includes("timed out connecting to cdp") ||
    lower.includes("cdp target.createbrowsercontext timed out") ||
    lower.includes("cdp target.createtarget timed out") ||
    lower.includes("chrome browser session missing") ||
    lower.includes("chrome exited early") ||
    lower.includes("econnrefused") ||
    lower.includes("econnreset")
  );
}

export async function runWithSingleFlightRecovery<T>(
  attempt: () => Promise<T>,
  needsRecovery: (result: T) => boolean,
  recover: () => Promise<void>,
): Promise<T> {
  const first = await attempt();
  if (!needsRecovery(first)) return first;
  await recover();
  return await attempt();
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private open = true;
  private pending = new Map<number, PendingRpc>();
  private listeners = new Map<string, Array<(params: JsonObject) => void>>();
  private onDisconnect: (() => void) | null = null;

  private constructor(ws: WebSocket) {
    this.ws = ws;
    const markDisconnected = (reason: string): void => {
      if (!this.open) return;
      this.open = false;
      for (const entry of this.pending.values()) {
        entry.reject(new Error(reason));
      }
      this.pending.clear();
      if (this.onDisconnect) this.onDisconnect();
    };
    ws.addEventListener("close", () => markDisconnected("CDP session disconnected"));
    ws.addEventListener("error", () => markDisconnected("CDP session WebSocket error"));
    ws.addEventListener("message", (event) => {
      const raw = String(event.data);
      const parsed = asObject(parseJsonValue(raw, "cdp-message"), "cdp-message");
      const idVal = parsed.id;
      if (idVal !== undefined && idVal !== null) {
        const id = asNumber(idVal, "cdp.id");
        const entry = this.pending.get(id);
        if (!entry) return;
        this.pending.delete(id);
        if (parsed.error !== undefined && parsed.error !== null) {
          const errObj = asObject(parsed.error, "cdp.error");
          entry.reject(new Error(optionalString(errObj, "message", "CDP error")));
        } else {
          const res = parsed.result ? asObject(parsed.result, "cdp.result") : {};
          entry.resolve(res);
        }
        return;
      }
      const methodVal = parsed.method;
      if (methodVal !== undefined && methodVal !== null) {
        const method = asString(methodVal, "cdp.method");
        const params = parsed.params ? asObject(parsed.params, "cdp.params") : {};
        const handlers = this.listeners.get(method);
        if (handlers) {
          for (const handler of handlers) handler(params);
        }
      }
    });
  }

  static connect(wsUrl: string): Promise<CdpSession> {
    return new Promise((resolveConn, rejectConn) => {
      const ws = new WebSocket(wsUrl);
      const timer = setTimeout(() => {
        ws.close();
        rejectConn(new Error(`Timed out connecting to CDP ${wsUrl}`));
      }, 10_000);
      ws.addEventListener("open", () => {
        clearTimeout(timer);
        resolveConn(new CdpSession(ws));
      });
      ws.addEventListener("error", () => {
        clearTimeout(timer);
        rejectConn(new Error(`WebSocket error connecting to CDP ${wsUrl}`));
      });
    });
  }

  isOpen(): boolean {
    return this.open && this.ws.readyState === WebSocket.OPEN;
  }

  setDisconnectHandler(handler: () => void): void {
    this.onDisconnect = handler;
  }

  on(method: string, handler: (params: JsonObject) => void): void {
    const list = this.listeners.get(method) ?? [];
    list.push(handler);
    this.listeners.set(method, list);
  }

  call(method: string, params: JsonObject, timeoutMs = 15_000): Promise<JsonObject> {
    if (!this.isOpen()) {
      return Promise.reject(new Error("CDP session disconnected"));
    }
    const id = this.nextId++;
    return new Promise((resolveCall, rejectCall) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectCall(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (res) => {
          clearTimeout(timer);
          resolveCall(res);
        },
        reject: (err) => {
          clearTimeout(timer);
          rejectCall(err);
        },
      });
      try {
        this.ws.send(JSON.stringify({ id, method, params }));
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        rejectCall(err instanceof Error ? err : new Error("CDP WebSocket send failed"));
      }
    });
  }

  close(): void {
    this.open = false;
    this.onDisconnect = null;
    for (const entry of this.pending.values()) {
      entry.reject(new Error("CDP session closed"));
    }
    this.pending.clear();
    try {
      this.ws.close();
    } catch {
      // Ignore close on already-closed socket.
    }
  }
}

export const DOM_INSPECT_SCRIPT = `(() => {
  const doc = document;
  const body = doc.body;
  const root = doc.documentElement;
  const rawText = body && body.innerText ? body.innerText : (root ? root.textContent || "" : "");
  const cleanText = rawText.replace(/\\s+/g, " ").trim();
  const words = cleanText ? cleanText.split(" ").filter(Boolean).length : 0;

  const imgs = Array.from(doc.querySelectorAll("img"));
  let imgLoaded = 0;
  let imgBroken = 0;
  for (const img of imgs) {
    if (img.complete && img.naturalWidth > 0) imgLoaded++;
    else if (img.complete && (img.getAttribute("src") || img.getAttribute("srcset"))) imgBroken++;
  }

  const svgs = doc.querySelectorAll("svg").length;
  const canvases = doc.querySelectorAll("canvas").length;
  const iframes = doc.querySelectorAll("iframe").length;
  const stylesheets = doc.styleSheets ? doc.styleSheets.length : 0;
  const links = doc.querySelectorAll("a[href]").length;
  const inputs = doc.querySelectorAll("input, textarea, select").length;
  const buttons = doc.querySelectorAll("button, [role='button']").length;

  const scrollWidth = root ? root.scrollWidth : 0;
  const scrollHeight = root ? root.scrollHeight : 0;
  const horizontalOverflowPx = Math.max(0, scrollWidth - window.innerWidth);

  const lowerTitle = (doc.title || "").toLowerCase();
  const lowerBody = cleanText.toLowerCase().slice(0, 2000);
  const hasTurnstile = Boolean(doc.querySelector("iframe[src*='challenges.cloudflare.com'], .cf-turnstile, #challenge-running, #cf-challenge-running"));
  const hasCaptcha = Boolean(doc.querySelector("iframe[src*='recaptcha'], iframe[src*='hcaptcha'], .g-recaptcha, .h-captcha"));
  const challengeText =
    lowerTitle.includes("just a moment") ||
    lowerTitle.includes("attention required") ||
    lowerBody.includes("verify you are human") ||
    lowerBody.includes("checking your browser before accessing") ||
    lowerBody.includes("enable javascript and cookies to continue") ||
    lowerBody.includes("access to this page has been denied");
  let challengeKind = "";
  if (hasTurnstile || lowerTitle.includes("just a moment")) challengeKind = "cloudflare-challenge";
  else if (hasCaptcha && words < 150) challengeKind = "captcha";
  else if (challengeText && words < 180) challengeKind = "anti-bot-challenge";

  const authWallDetected =
    (lowerTitle.includes("sign in") || lowerTitle.includes("log in")) &&
    words < 120 &&
    doc.querySelectorAll("input[type='password']").length > 0;

  const consentOverlayDetected =
    words < 80 &&
    (lowerBody.includes("accept all") || lowerBody.includes("cookie settings") || lowerBody.includes("before you continue to"));

  const landmarkTags = ["header", "nav", "main", "h1", "footer", "article"];
  const landmarks = [];
  for (const tag of landmarkTags) {
    const el = doc.querySelector(tag);
    if (!el) continue;
    const rect = el.getBoundingClientRect();
    landmarks.push({
      tag,
      x: Math.round(rect.x),
      y: Math.round(rect.y),
      w: Math.round(rect.width),
      h: Math.round(rect.height),
      textLength: (el.innerText || "").trim().length
    });
  }

  let interactiveLinksCount = 0;
  for (const a of Array.from(doc.querySelectorAll("a[href]")).slice(0, 100)) {
    const r = a.getBoundingClientRect();
    if (r.width > 0 && r.height > 0) interactiveLinksCount++;
  }
  let interactiveControlsCount = 0;
  for (const c of Array.from(doc.querySelectorAll("input, button, select, textarea")).slice(0, 100)) {
    const r = c.getBoundingClientRect();
    if (r.width > 0 && r.height > 0) interactiveControlsCount++;
  }

  return {
    finalUrl: location.href,
    title: doc.title || "",
    visibleTextSample: cleanText.slice(0, 1200),
    visibleTextLength: cleanText.length,
    wordCount: words,
    htmlLength: root ? root.outerHTML.length : 0,
    imgTotal: imgs.length,
    imgLoaded,
    imgBroken,
    svgCount: svgs,
    canvasCount: canvases,
    iframeCount: iframes,
    stylesheetCount: stylesheets,
    linkCount: links,
    inputCount: inputs,
    buttonCount: buttons,
    scrollWidth,
    scrollHeight,
    horizontalOverflowPx,
    challengeDetected: Boolean(challengeKind),
    challengeKind,
    authWallDetected,
    consentOverlayDetected,
    interactiveLinksCount,
    interactiveControlsCount,
    scrollableY: scrollHeight > window.innerHeight + 10,
    landmarks
  };
})()`;

const INTERACTION_PROBE_SCRIPT = `(() => {
  const prevY = window.scrollY;
  const maxScroll = Math.max(0, (document.documentElement ? document.documentElement.scrollHeight : 0) - window.innerHeight);
  let scrollWorked = false;
  if (maxScroll > 20) {
    window.scrollTo(0, Math.min(400, maxScroll));
    scrollWorked = window.scrollY > prevY;
  }
  let focusTested = false;
  let focusWorked = false;
  const target = document.querySelector("input:not([type='hidden']), textarea, select, button, a[href]");
  if (target && typeof target.focus === "function") {
    focusTested = true;
    target.focus();
    focusWorked = document.activeElement === target;
  }
  return {
    scrollTested: maxScroll > 20,
    scrollWorked,
    focusTested,
    focusWorked
  };
})()`;

function sleep(ms: number): Promise<void> {
  return new Promise((done) => {
    setTimeout(done, ms);
  });
}

export class ChromeOracle {
  private binaryPath: string;
  private profileDir: string;
  private child: ChildProcessWithoutNullStreams | null = null;
  private httpBase = "";
  private browserWs = "";
  private browserSession: CdpSession | null = null;
  private restartInFlight: Promise<void> | null = null;
  private sessionGeneration = 0;
  public restartCount = 0;

  constructor(binaryPath: string, profileDir: string) {
    this.binaryPath = binaryPath;
    this.profileDir = profileDir;
  }

  isConnected(): boolean {
    return (
      this.child !== null &&
      this.child.exitCode === null &&
      this.browserSession !== null &&
      this.browserSession.isOpen()
    );
  }

  async start(): Promise<void> {
    rmSync(this.profileDir, { recursive: true, force: true });
    mkdirSync(this.profileDir, { recursive: true });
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
        rejectWs(new Error(`Chrome for Testing failed to expose DevTools WS: ${stderrLog.slice(0, 400)}`));
      }, 15_000);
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
        rejectWs(new Error(`Chrome exited early (${code}/${signal}): ${stderrLog.slice(0, 400)}`));
      });
    });

    this.browserWs = wsUrl;
    const parsedUrl = new URL(wsUrl);
    this.httpBase = `http://${parsedUrl.host}`;
    const session = await CdpSession.connect(wsUrl);
    session.setDisconnectHandler(() => {
      if (this.browserSession === session) {
        this.browserSession = null;
      }
    });
    child.once("exit", () => {
      if (this.child === child) {
        this.child = null;
      }
      if (this.browserSession === session) {
        this.browserSession.close();
        this.browserSession = null;
      }
    });
    this.browserSession = session;
    this.sessionGeneration++;
  }

  async restart(): Promise<void> {
    if (this.restartInFlight) {
      await this.restartInFlight;
      return;
    }
    this.restartInFlight = (async () => {
      this.restartCount++;
      console.warn(`cdp-oracle: restarting Chrome for Testing (restart #${this.restartCount})`);
      await this.stop();
      await this.start();
    })();
    try {
      await this.restartInFlight;
    } finally {
      this.restartInFlight = null;
    }
  }

  private async ensureSession(): Promise<{ session: CdpSession; generation: number }> {
    if (this.restartInFlight) {
      await this.restartInFlight;
    }
    if (!this.isConnected()) {
      if (this.sessionGeneration === 0) {
        await this.start();
      } else {
        await this.restart();
      }
    }
    const session = this.browserSession;
    if (!session) throw new Error("Chrome browser session missing");
    return { session, generation: this.sessionGeneration };
  }

  private async recoverIfNeeded(failedGeneration: number, errorMessage: string): Promise<void> {
    if (!this.isConnected() || isCdpTransportError(errorMessage)) {
      // Only restart if another concurrent worker has not already moved to a newer session.
      if (this.sessionGeneration === failedGeneration) {
        await this.restart();
      } else if (this.restartInFlight) {
        await this.restartInFlight;
      }
    } else {
      await sleep(750);
    }
  }

  async stop(): Promise<void> {
    if (this.browserSession) {
      this.browserSession.close();
      this.browserSession = null;
    }
    if (this.child) {
      const proc = this.child;
      this.child = null;
      proc.kill("SIGKILL");
      await new Promise<void>((done) => {
        proc.once("exit", () => done());
        setTimeout(done, 1000);
      });
    }
    rmSync(this.profileDir, { recursive: true, force: true });
  }

  async capturePage(
    url: string,
    width: number,
    height: number,
    screenshotPath: string,
    timeoutMs: number,
  ): Promise<ChromePageCapture> {
    let attemptGen = this.sessionGeneration;
    let lastError = "";
    return await runWithSingleFlightRecovery(
      async () => {
        attemptGen = this.sessionGeneration;
        const res = await this.capturePageAttempt(url, width, height, screenshotPath, timeoutMs);
        lastError = res.error;
        return res;
      },
      (res) => res.httpStatus === 0 && (!this.isConnected() || isCdpTransportError(res.error) || !res.ok),
      async () => {
        await this.recoverIfNeeded(
          attemptGen,
          lastError || (this.isConnected() ? "" : "CDP session disconnected"),
        );
      },
    );
  }

  private async capturePageAttempt(
    url: string,
    width: number,
    height: number,
    screenshotPath: string,
    timeoutMs: number,
  ): Promise<ChromePageCapture> {
    const started = Date.now();
    const baseResult: ChromePageCapture = {
      ok: false,
      error: "",
      elapsedMs: 0,
      requestedUrl: url,
      finalUrl: url,
      httpStatus: 0,
      contentType: "",
      redirectCount: 0,
      title: "",
      visibleTextSample: "",
      visibleTextLength: 0,
      wordCount: 0,
      htmlLength: 0,
      imgTotal: 0,
      imgLoaded: 0,
      imgBroken: 0,
      svgCount: 0,
      canvasCount: 0,
      iframeCount: 0,
      stylesheetCount: 0,
      linkCount: 0,
      inputCount: 0,
      buttonCount: 0,
      scrollWidth: 0,
      scrollHeight: 0,
      horizontalOverflowPx: 0,
      challengeDetected: false,
      challengeKind: "",
      authWallDetected: false,
      consentOverlayDetected: false,
      interactiveLinksCount: 0,
      interactiveControlsCount: 0,
      scrollableY: false,
      chromeScrollTested: false,
      chromeScrollWorked: false,
      chromeFocusTested: false,
      chromeFocusWorked: false,
      jsExceptions: [],
      consoleErrors: [],
      failedResources: [],
      landmarks: [],
      screenshotPath,
    };

    const { session: browser } = await this.ensureSession();

    let contextId = "";
    let targetId = "";
    let pageSession: CdpSession | null = null;

    try {
      const ctxRes = await browser.call("Target.createBrowserContext", { disposeOnDetach: true });
      contextId = asString(ctxRes.browserContextId, "browserContextId");

      const targetRes = await browser.call("Target.createTarget", {
        url: "about:blank",
        width,
        height,
        browserContextId: contextId,
      });
      targetId = asString(targetRes.targetId, "targetId");

      const pageWs = `${this.browserWs.replace(/\/devtools\/browser\/.*$/, "")}/devtools/page/${targetId}`;
      pageSession = await CdpSession.connect(pageWs);

      await pageSession.call("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: width < 500,
      });
      await pageSession.call("Emulation.setEmulatedMedia", {
        features: [{ name: "prefers-color-scheme", value: "light" }],
      });
      await pageSession.call("Network.enable", {});
      await pageSession.call("Page.enable", {});
      await pageSession.call("Runtime.enable", {});
      await pageSession.call("Log.enable", {});

      let docRequestId = "";
      let redirectCount = 0;
      let httpStatus = 0;
      let contentType = "";
      const requestUrls = new Map<string, string>();
      const requestTypes = new Map<string, string>();
      const jsExceptions: string[] = [];
      const consoleErrors: string[] = [];
      const failedResources: FailedSubresource[] = [];

      pageSession.on("Network.requestWillBeSent", (params) => {
        const reqId = optionalString(params, "requestId", "");
        const type = optionalString(params, "type", "Other");
        const reqObj = params.request ? asObject(params.request, "request") : {};
        const reqUrl = optionalString(reqObj, "url", "");
        if (reqId) {
          requestUrls.set(reqId, reqUrl);
          requestTypes.set(reqId, type);
        }
        if (type === "Document") {
          if (!docRequestId) docRequestId = reqId;
          if (params.redirectResponse) redirectCount++;
        }
      });

      pageSession.on("Network.responseReceived", (params) => {
        const reqId = optionalString(params, "requestId", "");
        const type = optionalString(params, "type", "Other");
        const resp = params.response ? asObject(params.response, "response") : {};
        const status = optionalNumber(resp, "status", 0);
        const respUrl = optionalString(resp, "url", requestUrls.get(reqId) ?? "");
        const mime = optionalString(resp, "mimeType", "");
        if (type === "Document" && (reqId === docRequestId || httpStatus === 0)) {
          httpStatus = status;
          contentType = mime;
          baseResult.finalUrl = respUrl || baseResult.finalUrl;
        } else if (status >= 400 && failedResources.length < 50) {
          failedResources.push({
            url: respUrl.slice(0, 240),
            resourceType: type,
            reason: `HTTP ${status}`,
            status,
          });
        }
      });

      pageSession.on("Network.loadingFailed", (params) => {
        const reqId = optionalString(params, "requestId", "");
        const type = optionalString(params, "type", requestTypes.get(reqId) ?? "Other");
        const reason = optionalString(params, "errorText", "loadingFailed");
        const canceled = params.canceled === true;
        if (canceled) return;
        const failedUrl = requestUrls.get(reqId) ?? "";
        if (type === "Document" && reqId === docRequestId && !baseResult.error) {
          baseResult.error = `Document load failed: ${reason}`;
        } else if (failedResources.length < 50) {
          failedResources.push({
            url: failedUrl.slice(0, 240),
            resourceType: type,
            reason,
            status: 0,
          });
        }
      });

      pageSession.on("Runtime.exceptionThrown", (params) => {
        if (jsExceptions.length >= 25) return;
        const details = params.exceptionDetails
          ? asObject(params.exceptionDetails, "exceptionDetails")
          : {};
        const text = optionalString(details, "text", "Uncaught exception");
        const excObj = details.exception ? asObject(details.exception, "exception") : {};
        const desc = optionalString(excObj, "description", "");
        jsExceptions.push((desc || text).split("\n")[0].slice(0, 240));
      });

      pageSession.on("Log.entryAdded", (params) => {
        if (consoleErrors.length >= 25) return;
        const entry = params.entry ? asObject(params.entry, "log.entry") : {};
        const level = optionalString(entry, "level", "");
        if (level === "error") {
          consoleErrors.push(optionalString(entry, "text", "").slice(0, 240));
        }
      });

      let markLoadFired: (() => void) | null = null;
      const waitForLoad = new Promise<void>((resolveLoad) => {
        const timer = setTimeout(() => {
          markLoadFired = null;
          resolveLoad();
        }, timeoutMs);
        markLoadFired = () => {
          clearTimeout(timer);
          markLoadFired = null;
          resolveLoad();
        };
      });
      pageSession.on("Page.loadEventFired", () => {
        if (markLoadFired) markLoadFired();
      });

      const navRes = await pageSession.call("Page.navigate", { url }, timeoutMs);
      if (navRes.errorText !== undefined && navRes.errorText !== null) {
        baseResult.error = asString(navRes.errorText, "Page.navigate.errorText");
        if (markLoadFired) markLoadFired();
      }

      await waitForLoad;
      // Give client-side hydration / web fonts / above-fold animations a brief deterministic settle.
      await sleep(900);

      if (!baseResult.error) {
        const evalRes = await pageSession.call(
          "Runtime.evaluate",
          { expression: DOM_INSPECT_SCRIPT, returnByValue: true, awaitPromise: false },
          8000,
        );
        const resultObj = evalRes.result ? asObject(evalRes.result, "eval.result") : {};
        if (resultObj.value !== undefined && resultObj.value !== null) {
          const dom = asObject(resultObj.value, "domInfo");
          baseResult.finalUrl = optionalString(dom, "finalUrl", baseResult.finalUrl);
          baseResult.title = optionalString(dom, "title", "");
          baseResult.visibleTextSample = optionalString(dom, "visibleTextSample", "");
          baseResult.visibleTextLength = optionalNumber(dom, "visibleTextLength", 0);
          baseResult.wordCount = optionalNumber(dom, "wordCount", 0);
          baseResult.htmlLength = optionalNumber(dom, "htmlLength", 0);
          baseResult.imgTotal = optionalNumber(dom, "imgTotal", 0);
          baseResult.imgLoaded = optionalNumber(dom, "imgLoaded", 0);
          baseResult.imgBroken = optionalNumber(dom, "imgBroken", 0);
          baseResult.svgCount = optionalNumber(dom, "svgCount", 0);
          baseResult.canvasCount = optionalNumber(dom, "canvasCount", 0);
          baseResult.iframeCount = optionalNumber(dom, "iframeCount", 0);
          baseResult.stylesheetCount = optionalNumber(dom, "stylesheetCount", 0);
          baseResult.linkCount = optionalNumber(dom, "linkCount", 0);
          baseResult.inputCount = optionalNumber(dom, "inputCount", 0);
          baseResult.buttonCount = optionalNumber(dom, "buttonCount", 0);
          baseResult.scrollWidth = optionalNumber(dom, "scrollWidth", 0);
          baseResult.scrollHeight = optionalNumber(dom, "scrollHeight", 0);
          baseResult.horizontalOverflowPx = optionalNumber(dom, "horizontalOverflowPx", 0);
          baseResult.challengeDetected = dom.challengeDetected === true;
          baseResult.challengeKind = optionalString(dom, "challengeKind", "");
          baseResult.authWallDetected = dom.authWallDetected === true;
          baseResult.consentOverlayDetected = dom.consentOverlayDetected === true;
          baseResult.interactiveLinksCount = optionalNumber(dom, "interactiveLinksCount", 0);
          baseResult.interactiveControlsCount = optionalNumber(dom, "interactiveControlsCount", 0);
          baseResult.scrollableY = dom.scrollableY === true;
          if (Array.isArray(dom.landmarks)) {
            baseResult.landmarks = dom.landmarks.map((item: JsonValue) => {
              const box = asObject(item, "landmark");
              return {
                tag: asString(box.tag, "landmark.tag"),
                x: asNumber(box.x, "landmark.x"),
                y: asNumber(box.y, "landmark.y"),
                w: asNumber(box.w, "landmark.w"),
                h: asNumber(box.h, "landmark.h"),
                textLength: asNumber(box.textLength, "landmark.textLength"),
              };
            });
          }
        }

        const shotRes = await pageSession.call(
          "Page.captureScreenshot",
          { format: "png", fromSurface: true },
          10_000,
        );
        const b64 = asString(shotRes.data, "screenshot.data");
        writeFileSync(screenshotPath, Buffer.from(b64, "base64"));

        // Run safe read-only scroll + focus interaction probe AFTER clean screenshot.
        const probeRes = await pageSession.call(
          "Runtime.evaluate",
          { expression: INTERACTION_PROBE_SCRIPT, returnByValue: true, awaitPromise: false },
          4000,
        );
        const probeVal = probeRes.result ? asObject(probeRes.result, "probe.result") : {};
        if (probeVal.value !== undefined && probeVal.value !== null) {
          const probe = asObject(probeVal.value, "probeInfo");
          baseResult.chromeScrollTested = probe.scrollTested === true;
          baseResult.chromeScrollWorked = probe.scrollWorked === true;
          baseResult.chromeFocusTested = probe.focusTested === true;
          baseResult.chromeFocusWorked = probe.focusWorked === true;
        }
        baseResult.ok = true;
      }

      baseResult.httpStatus = httpStatus;
      baseResult.contentType = contentType;
      baseResult.redirectCount = redirectCount;
      baseResult.jsExceptions = jsExceptions;
      baseResult.consoleErrors = consoleErrors;
      baseResult.failedResources = failedResources;
      if (httpStatus === 403 || httpStatus === 429) {
        if (!baseResult.challengeDetected) {
          baseResult.challengeDetected = true;
          baseResult.challengeKind = `http-${httpStatus}`;
        }
      } else if (httpStatus === 401) {
        baseResult.authWallDetected = true;
      }
      baseResult.elapsedMs = Date.now() - started;
      return baseResult;
    } catch (error) {
      baseResult.error = error instanceof Error ? error.message : String(error);
      baseResult.elapsedMs = Date.now() - started;
      return baseResult;
    } finally {
      if (pageSession) pageSession.close();
      if (targetId && this.browserSession) {
        await this.browserSession.call("Target.closeTarget", { targetId }).catch(() => {});
      }
      if (contextId && this.browserSession) {
        await this.browserSession
          .call("Target.disposeBrowserContext", { browserContextId: contextId })
          .catch(() => {});
      }
    }
  }

  async runPageJourney(
    url: string,
    width: number,
    height: number,
    timeoutMs: number,
    journeyScript: string,
  ): Promise<{ ok: boolean; value: string }> {
    const { session: browser } = await this.ensureSession();

    let contextId = "";
    let targetId = "";
    let pageSession: CdpSession | null = null;
    try {
      const ctxRes = await browser.call("Target.createBrowserContext", { disposeOnDetach: true });
      contextId = asString(ctxRes.browserContextId, "browserContextId");
      const targetRes = await browser.call("Target.createTarget", {
        url: "about:blank",
        width,
        height,
        browserContextId: contextId,
      });
      targetId = asString(targetRes.targetId, "targetId");
      const pageWs = `${this.browserWs.replace(/\/devtools\/browser\/.*$/, "")}/devtools/page/${targetId}`;
      pageSession = await CdpSession.connect(pageWs);
      await pageSession.call("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: width < 500,
      });
      await pageSession.call("Page.enable", {});
      await pageSession.call("Runtime.enable", {});

      let markLoadFired: (() => void) | null = null;
      const waitForLoad = new Promise<void>((resolveLoad) => {
        const timer = setTimeout(() => {
          markLoadFired = null;
          resolveLoad();
        }, timeoutMs);
        markLoadFired = () => {
          clearTimeout(timer);
          markLoadFired = null;
          resolveLoad();
        };
      });
      pageSession.on("Page.loadEventFired", () => {
        if (markLoadFired) markLoadFired();
      });
      await pageSession.call("Page.navigate", { url }, timeoutMs);
      await waitForLoad;
      await sleep(300);

      const evalRes = await pageSession.call(
        "Runtime.evaluate",
        { expression: journeyScript, awaitPromise: true, returnByValue: true },
        10_000,
      );
      const resObj = evalRes.result ? asObject(evalRes.result, "eval.result") : {};
      const val = resObj.value !== undefined && resObj.value !== null ? String(resObj.value) : "";
      return { ok: true, value: val };
    } catch (error) {
      return { ok: false, value: error instanceof Error ? error.message : String(error) };
    } finally {
      if (pageSession) pageSession.close();
      if (targetId && this.browserSession) {
        await this.browserSession.call("Target.closeTarget", { targetId }).catch(() => {});
      }
      if (contextId && this.browserSession) {
        await this.browserSession
          .call("Target.disposeBrowserContext", { browserContextId: contextId })
          .catch(() => {});
      }
    }
  }

  async executePinnedJourney(req: PinnedJourneyRequest): Promise<PinnedJourneyExecution> {
    let attemptGen = this.sessionGeneration;
    let lastReason = "";
    return await runWithSingleFlightRecovery(
      async () => {
        attemptGen = this.sessionGeneration;
        const res = await this.executePinnedJourneyAttempt(req);
        lastReason = res.reason;
        return res;
      },
      (res) => res.httpStatus === 0 && (res.status === "blocked-external" || !this.isConnected() || isCdpTransportError(res.reason)),
      async () => {
        await this.recoverIfNeeded(attemptGen, lastReason);
      },
    );
  }

  private async executePinnedJourneyAttempt(req: PinnedJourneyRequest): Promise<PinnedJourneyExecution> {
    const started = Date.now();
    const out: PinnedJourneyExecution = {
      status: "failed",
      reason: "",
      initialUrl: req.initialUrl,
      loadedUrl: req.initialUrl,
      finalUrl: req.initialUrl,
      httpStatus: 0,
      originAllowed: false,
      challengeOrAuthWall: false,
      challengeKind: "",
      preconditionMet: false,
      preconditionDetail: "",
      inputApplied: false,
      inputDetail: "",
      postconditionMet: false,
      postconditionDetail: "",
      jsExceptionsBefore: 0,
      jsExceptionsAfter: 0,
      resetCompleted: false,
      elapsedMs: 0,
    };

    const { session: browser } = await this.ensureSession();

    let contextId = "";
    let targetId = "";
    let pageSession: CdpSession | null = null;

    const isOriginAllowed = (rawUrl: string): boolean => {
      try {
        return req.allowedOrigins.includes(new URL(rawUrl).origin);
      } catch {
        return false;
      }
    };

    try {
      const ctxRes = await browser.call("Target.createBrowserContext", { disposeOnDetach: true });
      contextId = asString(ctxRes.browserContextId, "browserContextId");
      const targetRes = await browser.call("Target.createTarget", {
        url: "about:blank",
        width: req.width,
        height: req.height,
        browserContextId: contextId,
      });
      targetId = asString(targetRes.targetId, "targetId");
      const pageWs = `${this.browserWs.replace(/\/devtools\/browser\/.*$/, "")}/devtools/page/${targetId}`;
      pageSession = await CdpSession.connect(pageWs);

      await pageSession.call("Emulation.setDeviceMetricsOverride", {
        width: req.width,
        height: req.height,
        deviceScaleFactor: 1,
        mobile: req.width < 500,
      });
      await pageSession.call("Emulation.setEmulatedMedia", {
        features: [{ name: "prefers-color-scheme", value: "light" }],
      });
      await pageSession.call("Network.enable", {});
      await pageSession.call("Page.enable", {});
      await pageSession.call("Runtime.enable", {});

      let docRequestId = "";
      let httpStatus = 0;
      const jsExceptions: string[] = [];

      pageSession.on("Network.requestWillBeSent", (params) => {
        const reqId = optionalString(params, "requestId", "");
        const type = optionalString(params, "type", "Other");
        if (type === "Document" && !docRequestId) {
          docRequestId = reqId;
        }
      });

      pageSession.on("Network.responseReceived", (params) => {
        const reqId = optionalString(params, "requestId", "");
        const type = optionalString(params, "type", "Other");
        const resp = params.response ? asObject(params.response, "response") : {};
        const status = optionalNumber(resp, "status", 0);
        if (type === "Document" && (reqId === docRequestId || httpStatus === 0)) {
          httpStatus = status;
        }
      });

      pageSession.on("Runtime.exceptionThrown", (params) => {
        if (jsExceptions.length >= 25) return;
        const details = params.exceptionDetails
          ? asObject(params.exceptionDetails, "exceptionDetails")
          : {};
        jsExceptions.push(optionalString(details, "text", "Uncaught exception").slice(0, 200));
      });

      const navTimeout = Math.min(16_000, req.timeoutMs);
      let markLoadFired: (() => void) | null = null;
      const waitForLoad = new Promise<void>((resolveLoad) => {
        const timer = setTimeout(() => {
          markLoadFired = null;
          resolveLoad();
        }, navTimeout);
        markLoadFired = () => {
          clearTimeout(timer);
          markLoadFired = null;
          resolveLoad();
        };
      });
      pageSession.on("Page.loadEventFired", () => {
        if (markLoadFired) markLoadFired();
      });

      const navRes = await pageSession.call("Page.navigate", { url: req.initialUrl }, navTimeout);
      if (navRes.errorText !== undefined && navRes.errorText !== null) {
        const errText = asString(navRes.errorText, "Page.navigate.errorText");
        out.status = "blocked-external";
        out.reason = `navigation-failed: ${errText}`;
        out.elapsedMs = Date.now() - started;
        return out;
      }
      await waitForLoad;
      await sleep(900);

      out.httpStatus = httpStatus;
      const pollInitialDom = async (attemptsLeft: number): Promise<JsonObject> => {
        const evalInitial = await pageSession.call(
          "Runtime.evaluate",
          { expression: DOM_INSPECT_SCRIPT, returnByValue: true, awaitPromise: false },
          8000,
        );
        const initialResObj = evalInitial.result ? asObject(evalInitial.result, "eval.result") : {};
        const parsedDom =
          initialResObj.value !== undefined && initialResObj.value !== null
            ? asObject(initialResObj.value, "domInfo")
            : {};
        const words = optionalNumber(parsedDom, "wordCount", 0);
        if (
          attemptsLeft <= 1 ||
          words >= req.precondition.minVisibleWords ||
          parsedDom.challengeDetected === true ||
          parsedDom.authWallDetected === true ||
          httpStatus >= 400 ||
          httpStatus === 0
        ) {
          return parsedDom;
        }
        await sleep(250);
        return await pollInitialDom(attemptsLeft - 1);
      };
      const dom = await pollInitialDom(8);
      const wordCount = optionalNumber(dom, "wordCount", 0);
      out.loadedUrl = optionalString(dom, "finalUrl", req.initialUrl);
      out.finalUrl = out.loadedUrl;
      const urlChallengeKind = detectChallengeUrl(out.loadedUrl);
      const challengeDetected =
        dom.challengeDetected === true ||
        urlChallengeKind !== "" ||
        httpStatus === 403 ||
        httpStatus === 429;
      const authWallDetected = dom.authWallDetected === true || httpStatus === 401;
      out.challengeOrAuthWall = challengeDetected || authWallDetected;
      out.challengeKind =
        optionalString(dom, "challengeKind", "") ||
        urlChallengeKind ||
        (httpStatus === 401 || httpStatus === 403 || httpStatus === 429 ? `http-${httpStatus}` : "");
      out.originAllowed = isOriginAllowed(out.loadedUrl);
      out.jsExceptionsBefore = jsExceptions.length;

      if (httpStatus === 0) {
        out.status = "blocked-external";
        out.reason = "network-unreachable (HTTP 0)";
        out.elapsedMs = Date.now() - started;
        return out;
      }
      if (req.precondition.rejectChallengeOrAuthWall && out.challengeOrAuthWall) {
        out.status = "blocked-external";
        out.reason = `external-gate (${out.challengeKind || "challenge-or-auth"})`;
        out.elapsedMs = Date.now() - started;
        return out;
      }
      if (httpStatus < req.precondition.httpStatusMin || httpStatus > req.precondition.httpStatusMax) {
        out.status = "blocked-external";
        out.reason = `http-status-${httpStatus}`;
        out.elapsedMs = Date.now() - started;
        return out;
      }
      if (!out.originAllowed) {
        out.status = "failed";
        out.reason = `loaded-origin-not-allowed (${out.loadedUrl})`;
        out.elapsedMs = Date.now() - started;
        return out;
      }

      if (req.beforeScreenshotPath) {
        const beforeShot = await pageSession.call(
          "Page.captureScreenshot",
          { format: "png", fromSurface: true },
          8000,
        );
        writeFileSync(req.beforeScreenshotPath, Buffer.from(asString(beforeShot.data, "beforeShot"), "base64"));
      }

      const preExpr = `(() => {
        const sel = ${JSON.stringify(req.precondition.requiredSelector)};
        const nodes = Array.from(document.querySelectorAll(sel));
        const visible = nodes.filter((el) => {
          const r = el.getBoundingClientRect();
          const st = getComputedStyle(el);
          return r.width > 0 && r.height > 0 && st.visibility !== "hidden" && st.display !== "none";
        });
        return { matched: nodes.length, visible: visible.length };
      })()`;
      const preEval = await pageSession.call(
        "Runtime.evaluate",
        { expression: preExpr, returnByValue: true, awaitPromise: false },
        5000,
      );
      const preResObj = preEval.result ? asObject(preEval.result, "pre.result") : {};
      const preVal =
        preResObj.value !== undefined && preResObj.value !== null
          ? asObject(preResObj.value, "preVal")
          : {};
      const preVisible = optionalNumber(preVal, "visible", 0);
      out.preconditionMet = wordCount >= req.precondition.minVisibleWords && preVisible > 0;
      out.preconditionDetail = `http=${httpStatus}, words=${wordCount}/${req.precondition.minVisibleWords}, visibleTargets=${preVisible}`;
      if (!out.preconditionMet) {
        out.status = "failed";
        out.reason = `precondition-unmet (${out.preconditionDetail})`;
        out.jsExceptionsAfter = jsExceptions.length;
        out.elapsedMs = Date.now() - started;
        return out;
      }

      if (req.input.kind === "text-input") {
        const textToType = req.input.textValue ?? "aux engine";
        const locateExpr = locateInputExpression(req.input.selector, textToType.length);
        const locEval = await pageSession.call(
          "Runtime.evaluate",
          { expression: locateExpr, returnByValue: true, awaitPromise: false },
          5000,
        );
        const locObj = locEval.result ? asObject(locEval.result, "loc.result") : {};
        const loc = locObj.value ? asObject(locObj.value, "loc") : {};
        if (loc.found !== true) {
          out.status = "failed";
          out.reason = `input-target-not-found (${req.input.selector})`;
          out.jsExceptionsAfter = jsExceptions.length;
          out.elapsedMs = Date.now() - started;
          return out;
        }
        const cx = asNumber(loc.x, "loc.x");
        const cy = asNumber(loc.y, "loc.y");
        await pageSession.call("Input.dispatchMouseEvent", {
          type: "mousePressed",
          x: cx,
          y: cy,
          button: "left",
          clickCount: 1,
        });
        await pageSession.call("Input.dispatchMouseEvent", {
          type: "mouseReleased",
          x: cx,
          y: cy,
          button: "left",
          clickCount: 1,
        });
        await pageSession.call("Input.insertText", { text: textToType });
        await sleep(250);
        out.inputApplied = true;
        out.inputDetail = `typed "${textToType}" into <${optionalString(loc, "tag", "input")}> at (${cx},${cy})`;

        const verifyExpr = TYPED_VALUE_EXPRESSION;
        const verEval = await pageSession.call(
          "Runtime.evaluate",
          { expression: verifyExpr, returnByValue: true, awaitPromise: false },
          5000,
        );
        const verObj = verEval.result ? asObject(verEval.result, "ver.result") : {};
        const ver = verObj.value ? asObject(verObj.value, "ver") : {};
        const actualVal = optionalString(ver, "value", "");
        out.finalUrl = optionalString(ver, "finalUrl", out.loadedUrl);
        out.originAllowed = isOriginAllowed(out.finalUrl);
        const expectedFrag = req.postcondition.expectedTextFragment ?? textToType;
        out.postconditionMet =
          actualVal.includes(expectedFrag) &&
          (!req.postcondition.mustStayInAllowedOrigins || out.originAllowed);
        out.postconditionDetail = `value="${actualVal.slice(0, 60)}", originAllowed=${out.originAllowed}`;
      } else if (req.input.kind === "navigate-same-origin-link") {
        const pickLinkExpr = pickLinkExpression(req.input.selector, req.allowedOrigins);
        const pickEval = await pageSession.call(
          "Runtime.evaluate",
          { expression: pickLinkExpr, returnByValue: true, awaitPromise: false },
          5000,
        );
        const pickObj = pickEval.result ? asObject(pickEval.result, "pick.result") : {};
        const picked = pickObj.value ? asObject(pickObj.value, "picked") : {};
        if (picked.found !== true) {
          out.status = "failed";
          out.reason = "no-safe-same-origin-link-found";
          out.jsExceptionsAfter = jsExceptions.length;
          out.elapsedMs = Date.now() - started;
          return out;
        }
        const cx = asNumber(picked.x, "picked.x");
        const cy = asNumber(picked.y, "picked.y");
        const targetHref = asString(picked.href, "picked.href");

        let loadEventSeen = false;
        pageSession.on("Page.loadEventFired", () => {
          loadEventSeen = true;
        });

        await sleep(100);
        await pageSession.call("Input.dispatchMouseEvent", {
          type: "mousePressed",
          x: cx,
          y: cy,
          button: "left",
          clickCount: 1,
        });
        await pageSession.call("Input.dispatchMouseEvent", {
          type: "mouseReleased",
          x: cx,
          y: cy,
          button: "left",
          clickCount: 1,
        });

        const waitForUrlOrLoad = async (pollsLeft: number): Promise<void> => {
          if (loadEventSeen || pollsLeft <= 0) return;
          await sleep(250);
          if (loadEventSeen) return;
          try {
            const urlEval = await pageSession.call(
              "Runtime.evaluate",
              { expression: "location.href", returnByValue: true, awaitPromise: false },
              2000,
            );
            const urlObj = urlEval.result ? asObject(urlEval.result, "url.result") : {};
            const currentHref = optionalString(urlObj, "value", out.loadedUrl);
            if (currentHref !== out.loadedUrl) return;
          } catch {
            // Navigation in progress can momentarily interrupt Runtime.evaluate; keep polling.
          }
          await waitForUrlOrLoad(pollsLeft - 1);
        };
        await waitForUrlOrLoad(22);
        await sleep(600);

        out.inputApplied = true;
        out.inputDetail = `clicked "${optionalString(picked, "text", "")}" -> ${targetHref}`;

        const afterEval = await pageSession.call(
          "Runtime.evaluate",
          { expression: DOM_INSPECT_SCRIPT, returnByValue: true, awaitPromise: false },
          8000,
        );
        const afterObj = afterEval.result ? asObject(afterEval.result, "after.result") : {};
        const afterDom =
          afterObj.value !== undefined && afterObj.value !== null
            ? asObject(afterObj.value, "afterDom")
            : {};
        out.finalUrl = optionalString(afterDom, "finalUrl", out.loadedUrl);
        out.originAllowed = isOriginAllowed(out.finalUrl);
        const destWords = optionalNumber(afterDom, "wordCount", 0);
        const minDestWords = req.postcondition.minDestinationWords ?? 10;
        const urlChanged = out.finalUrl !== out.loadedUrl;
        out.postconditionMet =
          urlChanged &&
          destWords >= minDestWords &&
          (!req.postcondition.mustStayInAllowedOrigins || out.originAllowed);
        out.postconditionDetail = `urlChanged=${urlChanged} (${out.finalUrl}), destWords=${destWords}, originAllowed=${out.originAllowed}`;
      } else {
        const scrollDelta = req.input.scrollDeltaY ?? 360;
        const readScrollState = async (): Promise<{ scrollBefore: number; maxScroll: number }> => {
          const evalState = await pageSession.call(
            "Runtime.evaluate",
            {
              expression: `({ scrollY: window.scrollY, maxScroll: Math.max(0, (document.documentElement ? document.documentElement.scrollHeight : 0) - window.innerHeight) })`,
              returnByValue: true,
              awaitPromise: false,
            },
            4000,
          );
          const obj = evalState.result ? asObject(evalState.result, "scrollState") : {};
          const st = obj.value ? asObject(obj.value, "scrollStateVal") : {};
          return {
            scrollBefore: optionalNumber(st, "scrollY", 0),
            maxScroll: optionalNumber(st, "maxScroll", 0),
          };
        };
        let { scrollBefore, maxScroll } = await readScrollState();
        if (maxScroll < 60) {
          // Allow Shadow DOM / SPA containers a brief post-load settle before reading scrollHeight.
          await sleep(800);
          const retried = await readScrollState();
          scrollBefore = retried.scrollBefore;
          maxScroll = retried.maxScroll;
        }

        if (maxScroll >= 60) {
          await pageSession.call("Input.dispatchMouseEvent", {
            type: "mouseWheel",
            x: Math.round(req.width / 2),
            y: Math.round(req.height / 2),
            deltaX: 0,
            deltaY: scrollDelta,
          });
          await sleep(350);
        }

        const focusExpr = focusAfterScrollExpression(req.input.selector);
        const afterEval = await pageSession.call(
          "Runtime.evaluate",
          { expression: focusExpr, returnByValue: true, awaitPromise: false },
          5000,
        );
        const aObj = afterEval.result ? asObject(afterEval.result, "afterState") : {};
        const aState = aObj.value ? asObject(aObj.value, "aState") : {};
        const scrollAfter = optionalNumber(aState, "scrollY", 0);
        const focused = aState.focused === true;
        out.finalUrl = optionalString(aState, "finalUrl", out.loadedUrl);
        out.originAllowed = isOriginAllowed(out.finalUrl);
        const scrollDeltaActual = Math.round(scrollAfter - scrollBefore);
        const minScroll = req.postcondition.minScrollDeltaPx ?? 80;
        out.inputApplied = true;
        out.inputDetail = `wheel(${scrollDelta}px) + focus(<${optionalString(aState, "tag", "none")}>)`;
        const scrolledOk = maxScroll >= 60 && scrollDeltaActual >= minScroll;
        out.postconditionMet =
          (scrolledOk || focused) &&
          (!req.postcondition.mustStayInAllowedOrigins || out.originAllowed);
        out.postconditionDetail = `scrollDelta=${scrollDeltaActual}px (max=${maxScroll}px), focused=${focused}, originAllowed=${out.originAllowed}`;
      }

      if (req.afterScreenshotPath) {
        const afterShot = await pageSession.call(
          "Page.captureScreenshot",
          { format: "png", fromSurface: true },
          8000,
        );
        writeFileSync(req.afterScreenshotPath, Buffer.from(asString(afterShot.data, "afterShot"), "base64"));
      }

      out.jsExceptionsAfter = jsExceptions.length;
      out.status = out.postconditionMet ? "passed" : "failed";
      out.reason = out.postconditionMet ? "ok" : `postcondition-unmet (${out.postconditionDetail})`;
      out.elapsedMs = Date.now() - started;
      return out;
    } catch (error) {
      out.status = "failed";
      out.reason = error instanceof Error ? error.message : String(error);
      out.elapsedMs = Date.now() - started;
      return out;
    } finally {
      if (pageSession) pageSession.close();
      if (targetId && this.browserSession) {
        await this.browserSession.call("Target.closeTarget", { targetId }).catch(() => {});
      }
      if (contextId && this.browserSession) {
        await this.browserSession
          .call("Target.disposeBrowserContext", { browserContextId: contextId })
          .catch(() => {});
      }
      out.resetCompleted = true;
    }
  }
}

export function detectChallengeUrl(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    if (/\/cdn-cgi\/challenge-platform/i.test(parsed.pathname)) {
      return "url-cloudflare-challenge";
    }
    const query = parsed.search;
    if (/[?&](js_challenge|jsc_token|cf_chl_tk|cf_chl_rt_tk|__cf_chl_tk)=/i.test(query)) {
      return "url-js-challenge";
    }
    return "";
  } catch {
    return "";
  }
}

export function isChallengeFlagSet(capture: ChromePageCapture): boolean {
  return asBoolean(capture.challengeDetected, "challengeDetected");
}
