import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { PNG } from "pngjs";

const root = resolve(import.meta.dirname, "../..");
const pins = readFileSync(join(root, "corpus-pins.toml"), "utf8");
const version = /^\[oracle\.chrome-for-testing\][^[]*?^version = "([\d.]+)"/m.exec(pins)?.[1];
if (!version) throw new Error("Missing Chrome for Testing pin");
const chrome = join(root, ".corpora/oracles/chrome-for-testing", version,
  process.platform === "darwin"
    ? "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
    : "chrome-linux64/chrome");
const installed = execFileSync(chrome, ["--version"], { encoding: "utf8" }).trim();
if (!installed.endsWith(" " + version)) throw new Error(`Expected Chrome ${version}, got ${installed}`);

const width = 800;
const height = 600;
const aux = resolve(root, process.env.CARGO_TARGET_DIR ?? "target", "debug/ae-shell-headless");
const output = join(root, "target/compat");
mkdirSync(output, { recursive: true });
const run = mkdtempSync(join(output, "run-"));

function compare(actual: PNG, reference: PNG) {
  if (reference.width !== width || reference.height !== height) {
    throw new Error(`Unexpected Chrome viewport ${reference.width}x${reference.height}`);
  }
  if (actual.width !== width || actual.height !== height) return { outcome: "geometry" };

  let differentPixels = 0;
  let maxDelta = 0;
  let actualInk = 0;
  let referenceInk = 0;
  const diff = new PNG({ width, height });
  for (let i = 0; i < actual.data.length; i += 4) {
    if (actual.data.readUInt32BE(i) !== 0xffffffff) actualInk++;
    if (reference.data.readUInt32BE(i) !== 0xffffffff) referenceInk++;
    if (actual.data.readUInt32BE(i) === reference.data.readUInt32BE(i)) continue;
    differentPixels++;
    for (let j = i; j < i + 4; j++) {
      maxDelta = Math.max(maxDelta, Math.abs(actual.data[j] - reference.data[j]));
    }
    diff.data.writeUInt32BE(0xff0055ff, i);
  }
  let outcome = differentPixels ? "pixel-difference" : "match";
  if (!actualInk || !referenceInk) outcome = "blank";
  return { outcome, differentPixels, maxDelta, actualInk, referenceInk, diff };
}

function measure(input: string, prefix: string) {
  const reference = prefix + ".chrome.png";
  const actual = prefix + ".aux.png";
  const report = prefix + ".json";
  execFileSync(chrome, [
    "--headless", "--disable-gpu", "--hide-scrollbars", "--no-first-run",
    "--force-device-scale-factor=1", `--window-size=${width},${height}`,
    "--screenshot=" + reference, pathToFileURL(input).href,
  ], { timeout: 30000, stdio: "pipe" });
  const result = spawnSync(aux, [
    "render", input, actual, "--width", String(width), "--height", String(height), "--report", report,
  ], { encoding: "utf8", timeout: 30000 });
  if (result.error && "code" in result.error && result.error.code === "ETIMEDOUT") {
    return { outcome: "timeout", stderr: result.stderr };
  }
  if (result.error) throw result.error;
  if (result.signal) return { outcome: "crash", signal: result.signal };
  const telemetry = JSON.parse(readFileSync(report, "utf8"));
  if (telemetry.schema !== 1) throw new Error("Unsupported Aux report schema");
  if (result.status !== 0) return { outcome: "render-error", telemetry, stderr: result.stderr };
  const { diff, ...pixels } = compare(PNG.sync.read(readFileSync(actual)), PNG.sync.read(readFileSync(reference)));
  if (diff && pixels.differentPixels) writeFileSync(prefix + ".diff.png", PNG.sync.write(diff));
  let outcome = pixels.outcome;
  if (telemetry.resource_failures) outcome = "resource-error";
  if (telemetry.script_errors) outcome = "script-error";
  if (telemetry.reftest_wait || telemetry.resource_timeouts) outcome = "timeout";
  return { outcome, pixels, telemetry };
}

const rows = [];
for (const group of ["controls", "pages"]) {
  const directory = join(import.meta.dirname, "fixtures", group);
  const files = readdirSync(directory).filter(file => file.endsWith(".html")).toSorted();
  if (!files.length) throw new Error(`No fixtures in ${directory}`);
  for (const file of files) {
    const name = basename(file, ".html");
    const expected = group === "controls" ? name : "match";
    const result = measure(join(directory, file), join(run, group + "-" + name));
    console.log(`${group}/${name}: ${result.outcome}`);
    rows.push({ group, name, expected, ...result });
    if (result.outcome !== expected) process.exitCode = 1;
  }
}
const summary = join(run, "summary.json");
writeFileSync(summary, JSON.stringify({ version, width, height, rows }, null, 2) + "\n");
console.log(summary);
