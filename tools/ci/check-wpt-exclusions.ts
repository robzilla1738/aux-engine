import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const PROTECTED_STANDARD_DIRS = new Set([
  "css",
  "css-break",
  "dom",
  "editing",
  "encoding",
  "fetch",
  "html",
  "IndexedDB",
  "service-workers",
  "streams",
  "url",
  "wasm",
  "webgpu",
  "webrtc",
]);

interface ExclusionEntry {
  directory: string;
  reason: string;
}

function parseExclusions(source: string): ExclusionEntry[] {
  const entries: ExclusionEntry[] = [];
  let currentDir = "";
  let currentReason = "";
  let inBlock = false;

  const flush = (): void => {
    if (!inBlock) return;
    if (currentDir.length === 0 || currentReason.length === 0) {
      throw new Error("wpt-exclusions.toml entry missing `directory` or `reason`");
    }
    entries.push({ directory: currentDir, reason: currentReason });
    currentDir = "";
    currentReason = "";
    inBlock = false;
  };

  for (const rawLine of source.split("\n")) {
    const line = rawLine.trim();
    if (line.length === 0 || line.startsWith("#")) continue;
    if (line === "[[exclusion]]") {
      flush();
      inBlock = true;
      continue;
    }
    if (!inBlock) continue;

    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const key = line.slice(0, eq).trim();
    const value = line.slice(eq + 1).trim().replace(/^"|"$/g, "");
    if (key === "directory") currentDir = value;
    if (key === "reason") currentReason = value;
  }
  flush();
  return entries;
}

const manifestPath = resolve(process.cwd(), "wpt-exclusions.toml");
const entries = parseExclusions(readFileSync(manifestPath, "utf8"));

const seen = new Set<string>();
for (const entry of entries) {
  if (PROTECTED_STANDARD_DIRS.has(entry.directory)) {
    throw new Error(`Standard WPT directory '${entry.directory}' may not be excluded`);
  }
  if (seen.has(entry.directory)) {
    throw new Error(`Duplicate WPT exclusion '${entry.directory}'`);
  }
  seen.add(entry.directory);
}
