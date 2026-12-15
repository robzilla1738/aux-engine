// Chrome for Testing CDP differential oracle driver.
// Captures screenshots, HTTP status, final URL, failed subresources, JS exceptions,
// visible text, layout landmarks, and safe read-only interaction probes.

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

  const candidates = [
    join(repoRoot, relPath),
    resolve(repoRoot, "../..", relPath),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return { version, binaryPath: candidate };
    }
  }
  throw new Error(
    `Chrome for Testing ${version} not found (checked ${candidates.join(", ")}). Run tools/ci/provision-corpora.ts.`,
  );
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, PendingRpc>();
  private listeners = new Map<string, Array<(params: JsonObject) => void>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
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

  on(method: string, handler: (params: JsonObject) => void): void {
    const list = this.listeners.get(method) ?? [];
    list.push(handler);
    this.listeners.set(method, list);
  }

  call(method: string, params: JsonObject, timeoutMs = 15_000): Promise<JsonObject> {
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
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  close(): void {
    for (const entry of this.pending.values()) {
      entry.reject(new Error("CDP session closed"));
    }
    this.pending.clear();
    this.ws.close();
  }
}

const DOM_INSPECT_SCRIPT = `(() => {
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

  constructor(binaryPath: string, profileDir: string) {
    this.binaryPath = binaryPath;
    this.profileDir = profileDir;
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
    this.browserSession = await CdpSession.connect(wsUrl);
  }

  async restart(): Promise<void> {
    await this.stop();
    await this.start();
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
    const first = await this.capturePageAttempt(url, width, height, screenshotPath, timeoutMs);
    if (first.httpStatus === 0) {
      await new Promise((done) => setTimeout(done, 750));
      return await this.capturePageAttempt(url, width, height, screenshotPath, timeoutMs);
    }
    return first;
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

    if (!this.browserSession) {
      await this.start();
    }
    const browser = this.browserSession;
    if (!browser) throw new Error("Chrome browser session missing");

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
    if (!this.browserSession) {
      await this.start();
    }
    const browser = this.browserSession;
    if (!browser) throw new Error("Chrome browser session missing");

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
}

export function isChallengeFlagSet(capture: ChromePageCapture): boolean {
  return asBoolean(capture.challengeDetected, "challengeDetected");
}
