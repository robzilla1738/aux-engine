// Journeys through the aux-rune window, over its automation socket. Input goes
// the way a person's does: through the window's own page events to the
// sandboxed renderer. Each journey is judged by the same in-page expressions as
// the Chrome oracle (`cdp-oracle.ts`).
//
//   node tools/compat/rune-journeys.ts --app <aux-rune> --fixtures
//   node tools/compat/rune-journeys.ts --app <aux-rune> --priority-only
//
// `--headless <ae-shell-headless>` also compares each journey's first frame,
// pixel for pixel, with the headless render of the same URL.

import { execFile, spawn, type ChildProcess } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import { createConnection, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import {
  DOM_INSPECT_SCRIPT,
  focusAfterScrollExpression,
  locateInputExpression,
  pickLinkExpression,
  TYPED_VALUE_EXPRESSION,
} from "./cdp-oracle.ts";
import { loadJourneyManifest, type PinnedJourneySpec } from "./journey-lab.ts";
import { asNumber, asObject, parseJsonValue, type JsonObject, type JsonValue } from "./json-schema.ts";
import { decodePng, encodePng, type RgbaImage } from "./png-codec.ts";

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

function sleep(ms: number): Promise<void> {
  return new Promise((done) => setTimeout(done, ms));
}

/** Asks `probe` until it answers something other than `undefined`. */
async function until<T>(
  what: string,
  timeoutMs: number,
  probe: () => Promise<T | undefined>,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  async function poll(): Promise<T> {
    const found = await probe();
    if (found !== undefined) return found;
    if (Date.now() > deadline) throw new Error(`timed out after ${timeoutMs} ms: ${what}`);
    await sleep(100);
    return poll();
  }
  return poll();
}

/** One running aux-rune and its automation channel. */
class Window {
  private readonly app: ChildProcess;
  private readonly socket: Socket;
  private readonly answers: ((line: string) => void)[] = [];
  private readonly dir: string;

  private constructor(app: ChildProcess, socket: Socket, dir: string) {
    this.app = app;
    this.socket = socket;
    this.dir = dir;
    createInterface({ input: socket }).on("line", (line) => this.answers.shift()?.(line));
    socket.on("close", () => {
      for (const answer of this.answers.splice(0)) {
        answer(JSON.stringify({ ok: false, error: "aux-rune hung up" }));
      }
    });
  }

  static async start(binary: string): Promise<Window> {
    // A socket path has a short limit, so it goes in a directory of its own.
    const dir = mkdtempSync(join(tmpdir(), "arj-"));
    const path = join(dir, "s");
    const app = spawn(binary, ["--automation", path], { stdio: ["ignore", "inherit", "inherit"] });
    const socket = await until("aux-rune's socket", 30_000, async () => {
      if (app.exitCode !== null) throw new Error(`aux-rune exited with ${app.exitCode}`);
      return await new Promise<Socket | undefined>((done) => {
        const attempt = createConnection(path);
        attempt.once("connect", () => done(attempt));
        attempt.once("error", () => done(undefined));
      });
    });
    return new Window(app, socket, dir);
  }

  async ask(request: JsonObject): Promise<JsonObject> {
    const line = await new Promise<string>((done) => {
      this.answers.push(done);
      this.socket.write(`${JSON.stringify(request)}\n`);
    });
    const answer = asObject(parseJsonValue(line), "answer");
    return answer;
  }

  async command(request: JsonObject): Promise<JsonObject> {
    const answer = await this.ask(request);
    if (answer.ok !== true) {
      throw new Error(`${String(request.cmd)}: ${String(answer.error)}`);
    }
    return answer;
  }

  /** The value `expression` has in the page. */
  async evaluate(expression: string): Promise<JsonValue | undefined> {
    const answer = await this.command({
      cmd: "evaluate",
      source: `JSON.stringify(${expression})`,
    });
    const value = String(answer.value);
    return value === "undefined" ? undefined : parseJsonValue(value);
  }

  async object(expression: string): Promise<JsonObject> {
    const value = await this.evaluate(expression);
    if (value === undefined) throw new Error("page value is undefined");
    return asObject(value, "page value");
  }

  async state(): Promise<JsonObject> {
    return await this.command({ cmd: "state" });
  }

  async tab(): Promise<JsonObject> {
    return asObject((await this.state()).tab, "tab");
  }

  /**
   * Waits for a document committed after `commits` to finish loading; with
   * `url`, for the one that was asked for under it.
   */
  async loaded(commits: number, timeoutMs: number, url?: string): Promise<JsonObject> {
    return await until(`${url ?? "the page"} to load`, timeoutMs, async () => {
      const tab = await this.tab();
      if (url !== undefined && tab.requested !== url) return undefined;
      if (tab.phase === "failed" || tab.phase === "crashed") {
        throw new Error(`load ${String(tab.phase)}: ${String(tab.detail)}`);
      }
      return Number(tab.commits) > commits && tab.phase === "ready" ? tab : undefined;
    });
  }

  async navigate(url: string, timeoutMs = 30_000): Promise<JsonObject> {
    const before = Number((await this.tab()).commits);
    await this.command({ cmd: "navigate", url });
    return await this.loaded(before, timeoutMs, url);
  }

  /** Types `text` one key at a time, as fast as the page takes it. */
  async type(text: string): Promise<void> {
    await [...text].reduce(
      (typed, character) =>
        typed.then(async () => {
          await this.command({ cmd: "type", text: character });
        }),
      Promise.resolve(),
    );
  }

  /** The newest frame's pixels. */
  async frame(): Promise<RgbaImage> {
    const path = join(this.dir, "frame.rgba");
    const answer = await this.command({ cmd: "screenshot", path });
    return {
      width: Number(answer.width),
      height: Number(answer.height),
      data: new Uint8Array(readFileSync(path)),
    };
  }

  async quit(): Promise<void> {
    await this.ask({ cmd: "quit" });
    this.socket.destroy();
    const exited = new Promise<boolean>((done) => {
      if (this.app.exitCode !== null) done(true);
      this.app.once("exit", () => done(true));
      setTimeout(() => done(false), 10_000);
    });
    if (!(await exited)) this.app.kill("SIGKILL");
    rmSync(this.dir, { recursive: true, force: true });
  }
}

interface Outcome {
  id: string;
  passed: boolean;
  detail: string;
  /** Pixels differing from the headless render, when that was compared. */
  differingPixels?: number;
}

function differing(a: RgbaImage, b: RgbaImage): number {
  if (a.width !== b.width || a.height !== b.height) return Math.max(a.width * a.height, 1);
  let count = 0;
  for (let at = 0; at < a.data.length; at += 4) {
    if (a.data[at] !== b.data[at] || a.data[at + 1] !== b.data[at + 1] || a.data[at + 2] !== b.data[at + 2]) {
      count += 1;
    }
  }
  return count;
}

/** Runs without blocking this process, which may be serving the page. */
async function headlessRender(binary: string, url: string, width: number, height: number): Promise<RgbaImage> {
  const dir = mkdtempSync(join(tmpdir(), "arj-headless-"));
  const png = join(dir, "page.png");
  try {
    await promisify(execFile)(binary, ["render", url, png, "--width", String(width), "--height", String(height)], {
      timeout: 60_000,
    });
    return decodePng(readFileSync(png));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function originAllowed(spec: PinnedJourneySpec, url: string): boolean {
  return spec.allowedOrigins.includes(new URL(url).origin);
}

async function textInput(window: Window, spec: PinnedJourneySpec): Promise<[boolean, string]> {
  const text = spec.input.textValue ?? "aux engine";
  const field = await window.object(locateInputExpression(spec.input.selector, text.length));
  if (field.found !== true) return [false, `input-target-not-found (${spec.input.selector})`];
  await window.command({ cmd: "click", x: field.x, y: field.y });
  await window.type(text);
  await sleep(250);
  const typed = await window.object(TYPED_VALUE_EXPRESSION);
  const value = String(typed.value ?? "");
  const expected = spec.postcondition.expectedTextFragment ?? text;
  return [value.includes(expected), `value="${value.slice(0, 60)}"`];
}

async function followLink(window: Window, spec: PinnedJourneySpec): Promise<[boolean, string]> {
  const link = await window.object(pickLinkExpression(spec.input.selector, spec.allowedOrigins));
  if (link.found !== true) return [false, "no-safe-same-origin-link-found"];
  const before = await window.tab();
  await window.command({ cmd: "click", x: link.x, y: link.y });
  const after = await window.loaded(Number(before.commits), spec.timeoutMs);
  const words = Number((await window.object(DOM_INSPECT_SCRIPT)).wordCount ?? 0);
  const changed = after.url !== before.url;
  return [
    changed && words >= (spec.postcondition.minDestinationWords ?? 10),
    `urlChanged=${changed} (${String(after.url)}), destWords=${words}`,
  ];
}

async function scrollAndFocus(window: Window, spec: PinnedJourneySpec): Promise<[boolean, string]> {
  const read = `({ scrollY: window.scrollY, maxScroll: Math.max(0, (document.documentElement ? document.documentElement.scrollHeight : 0) - window.innerHeight) })`;
  const before = await window.object(read);
  const scrollable = Number(before.maxScroll) >= 60;
  if (scrollable) {
    await window.command({
      cmd: "scroll",
      x: Math.round(spec.viewport.width / 2),
      y: Math.round(spec.viewport.height / 2),
      dy: spec.input.scrollDeltaY ?? 360,
    });
    await sleep(350);
  }
  const after = await window.object(focusAfterScrollExpression(spec.input.selector));
  const delta = Math.round(Number(after.scrollY) - Number(before.scrollY));
  const scrolled = scrollable && delta >= (spec.postcondition.minScrollDeltaPx ?? 80);
  return [scrolled || after.focused === true, `scrollDelta=${delta}px, focused=${String(after.focused)}`];
}

async function journey(window: Window, spec: PinnedJourneySpec, headless: string | null): Promise<Outcome> {
  try {
    const { width, height } = spec.viewport;
    await window.command({ cmd: "viewport", width, height, scale: 1 });
    const tab = await window.navigate(spec.initialUrl, spec.timeoutMs);
    await sleep(500);
    const differingPixels = headless
      ? differing(await window.frame(), await headlessRender(headless, spec.initialUrl, width, height))
      : undefined;
    const page = await window.object(DOM_INSPECT_SCRIPT);
    const words = Number(page.wordCount ?? 0);
    const present = await window.evaluate(`!!document.querySelector(${JSON.stringify(spec.precondition.requiredSelector)})`);
    if (words < spec.precondition.minVisibleWords || present !== true) {
      return { id: spec.id, passed: false, detail: `precondition-unmet (words=${words}, selector=${String(present)})`, differingPixels };
    }
    let judged: [boolean, string];
    if (spec.input.kind === "text-input") judged = await textInput(window, spec);
    else if (spec.input.kind === "navigate-same-origin-link") judged = await followLink(window, spec);
    else judged = await scrollAndFocus(window, spec);
    const url = String((await window.tab()).url ?? tab.url);
    const allowed = !spec.postcondition.mustStayInAllowedOrigins || originAllowed(spec, url);
    return { id: spec.id, passed: judged[0] && allowed, detail: `${judged[1]}, originAllowed=${allowed}`, differingPixels };
  } catch (error) {
    return { id: spec.id, passed: false, detail: error instanceof Error ? error.message : String(error) };
  }
}

/** Serves the interaction fixtures on a loopback port of its own. */
async function serveFixtures(): Promise<{ server: Server; port: number }> {
  const root = join(REPO, "tools/compat/interaction-fixtures");
  const server = createServer((request, response) => {
    const name = new URL(request.url ?? "/", "http://localhost").pathname.slice(1);
    if (!/^[a-z-]+\.html$/.test(name)) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    response.end(readFileSync(join(root, name)));
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const address = asObject(
    parseJsonValue(JSON.stringify(server.address()) ?? "null", "fixture address"),
    "fixture address",
  );
  const port = asNumber(address.port, "fixture port");
  if (!Number.isInteger(port) || port <= 0) throw new Error("no fixture port");
  return { server, port };
}

function check(condition: boolean, detail: string): [boolean, string] {
  return [condition, detail];
}

/**
 * What the window itself has to do, on local pages: the three journey kinds,
 * history, tabs in processes of their own, and recovery of a page whose process
 * is killed while another tab carries on.
 */
async function fixtureJourneys(window: Window, port: number, headless: string | null): Promise<Outcome[]> {
  const url = (name: string, host = "127.0.0.1") => `http://${host}:${port}/${name}`;
  const outcomes: Outcome[] = [];
  const step = async (id: string, run: () => Promise<[boolean, string]>): Promise<void> => {
    try {
      const [passed, detail] = await run();
      outcomes.push({ id, passed, detail });
    } catch (error) {
      outcomes.push({ id, passed: false, detail: error instanceof Error ? error.message : String(error) });
    }
  };
  await window.command({ cmd: "viewport", width: 1000, height: 700, scale: 1 });

  await step("pixels-equal-headless", async () => {
    if (!headless) return check(true, "not compared: no --headless");
    const counts: string[] = [];
    let total = 0;
    await ["forms.html", "links.html", "scroll.html", "focus.html"].reduce(
      (done, name) =>
        done.then(async () => {
          await window.navigate(url(name));
          await sleep(400);
          const count = differing(await window.frame(), await headlessRender(headless, url(name), 1000, 700));
          total += count;
          counts.push(`${name}=${count}`);
        }),
      Promise.resolve(),
    );
    return check(total === 0, counts.join(" "));
  });

  await step("text-input", async () => {
    await window.navigate(url("forms.html"));
    const field = await window.object(locateInputExpression("#username", 10));
    await window.command({ cmd: "click", x: field.x, y: field.y });
    await window.type("aux engine");
    const value = await window.evaluate("document.getElementById('username').value");
    return check(value === "aux engine", `value=${String(value)}`);
  });

  await step("click", async () => {
    await window.navigate(url("links.html"));
    const link = await window.object(
      "(() => { const r = document.getElementById('nav-target').getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()",
    );
    await window.command({ cmd: "click", x: link.x, y: link.y });
    const log = await until("the link's listener", 5000, async () => {
      const text = await window.evaluate("document.getElementById('link-log').textContent");
      return text === "idle" ? undefined : String(text);
    });
    return check(log.includes("nav-target"), `log=${log}`);
  });

  await step("history", async () => {
    await window.navigate(url("forms.html"));
    await window.navigate(url("focus.html"));
    const commits = Number((await window.tab()).commits);
    await window.command({ cmd: "back" });
    const back = await window.loaded(commits, 30_000);
    await window.command({ cmd: "forward" });
    const forward = await window.loaded(Number(back.commits), 30_000);
    return check(
      back.url === url("forms.html") && forward.url === url("focus.html"),
      `back=${String(back.url)}, forward=${String(forward.url)}`,
    );
  });

  await step("scroll", async () => {
    await window.navigate(url("scroll.html"));
    await window.command({ cmd: "scroll", x: 500, y: 350, dy: 360 });
    const scrolled = await until("the page to scroll and say so", 5000, async () => {
      const seen = await window.object(
        "({ y: window.scrollY, told: document.getElementById('scroll-readout').textContent })",
      );
      return Number(seen.y) > 0 && seen.told === `y=${Math.round(Number(seen.y))}` ? Number(seen.y) : undefined;
    });
    return check(scrolled >= 80, `scrollY=${scrolled}`);
  });

  await step("a-killed-page-leaves-the-rest", async () => {
    await window.navigate(url("forms.html"));
    const first = await window.state();
    await window.command({ cmd: "new_tab" });
    // Another host name is another site, so another process.
    await window.navigate(url("links.html", "localhost"));
    const second = await window.state();
    const pids = [Number(first.rendererPid), Number(second.rendererPid)];
    if (!pids.every((pid) => pid > 0) || pids[0] === pids[1]) return check(false, `pids=${pids.join()}`);
    process.kill(pids[1], "SIGKILL");
    const crashed = await until("the crash", 15_000, async () => {
      const tab = await window.tab();
      return tab.phase === "crashed" ? tab : undefined;
    });
    await window.command({ cmd: "close_tab" });
    const survivor = await window.evaluate("document.title");
    return check(
      String(survivor).includes("Forms"),
      `pids=${pids.join()}, crashed=${String(crashed.phase)}, other tab title=${String(survivor)}`,
    );
  });

  await step("reload-after-a-crash", async () => {
    await window.navigate(url("forms.html"));
    const before = await window.state();
    process.kill(Number(before.rendererPid), "SIGKILL");
    await until("the crash", 15_000, async () => {
      return (await window.tab()).phase === "crashed" ? true : undefined;
    });
    const commits = Number((await window.tab()).commits);
    await window.command({ cmd: "reload" });
    await window.loaded(commits, 30_000);
    const after = await window.state();
    return check(
      after.rendererPid !== before.rendererPid && (await window.evaluate("document.title")) !== "",
      `pid ${String(before.rendererPid)} then ${String(after.rendererPid)}`,
    );
  });

  return outcomes;
}

interface Options {
  app: string;
  fixtures: boolean;
  manifest: string;
  priorityOnly: boolean;
  sites: string[] | null;
  headless: string | null;
  out: string | null;
}

function parseOptions(argv: string[]): Options {
  const options: Options = {
    app: "",
    fixtures: false,
    manifest: join(REPO, "evidence/compat-lab/journeys-100.json"),
    priorityOnly: false,
    sites: null,
    headless: null,
    out: null,
  };
  for (let at = 0; at < argv.length; at += 1) {
    const flag = argv[at];
    const value = () => {
      at += 1;
      if (argv[at] === undefined) throw new Error(`${flag} needs a value`);
      return argv[at];
    };
    if (flag === "--app") options.app = resolve(value());
    else if (flag === "--fixtures") options.fixtures = true;
    else if (flag === "--manifest") options.manifest = resolve(value());
    else if (flag === "--priority-only") options.priorityOnly = true;
    else if (flag === "--sites") options.sites = value().split(",");
    else if (flag === "--headless") options.headless = resolve(value());
    else if (flag === "--out") options.out = resolve(value());
    else throw new Error(`unknown option ${flag}`);
  }
  if (!options.app) throw new Error("--app <path to aux-rune> is required");
  return options;
}

async function main(): Promise<void> {
  const options = parseOptions(process.argv.slice(2));
  const window = await Window.start(options.app);
  let outcomes: Outcome[] = [];
  try {
    if (options.fixtures) {
      const { server, port } = await serveFixtures();
      try {
        outcomes = await fixtureJourneys(window, port, options.headless);
      } finally {
        server.close();
      }
    } else {
      const manifest = loadJourneyManifest(options.manifest);
      const chosen = manifest.journeys.filter(
        (spec) => (!options.priorityOnly || spec.priority) && (!options.sites || options.sites.includes(spec.id)),
      );
      // One window, one journey at a time.
      await chosen.reduce(
        (done, spec) =>
          done.then(async () => {
            const outcome = await journey(window, spec, options.headless);
            outcomes.push(outcome);
            console.log(`${outcome.passed ? "PASS" : "FAIL"} ${outcome.id}  ${outcome.detail}`);
            if (options.out) {
              mkdirSync(options.out, { recursive: true });
              writeFileSync(join(options.out, `${spec.id}.png`), encodePng(await window.frame().catch(() => ({ width: 1, height: 1, data: new Uint8Array(4) }))));
            }
          }),
        Promise.resolve(),
      );
    }
  } finally {
    await window.quit();
  }
  if (options.fixtures) {
    for (const outcome of outcomes) {
      console.log(`${outcome.passed ? "PASS" : "FAIL"} ${outcome.id}  ${outcome.detail}`);
    }
  }
  const passed = outcomes.filter((outcome) => outcome.passed).length;
  const equal = outcomes.filter((outcome) => outcome.differingPixels === 0).length;
  const compared = outcomes.filter((outcome) => outcome.differingPixels !== undefined).length;
  console.log(`${passed}/${outcomes.length} passed${compared ? `; ${equal}/${compared} pixel-equal to headless` : ""}`);
  if (options.out) {
    mkdirSync(options.out, { recursive: true });
    writeFileSync(join(options.out, "report.json"), `${JSON.stringify({ outcomes }, null, 2)}\n`);
  }
  process.exitCode = passed === outcomes.length ? 0 : 1;
}

await main();
