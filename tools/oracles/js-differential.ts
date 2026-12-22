// Broad deterministic JavaScript differential oracle runner (TRUTH-25).
//
// Spec: Aux Engine SPEC §24 (automated differential oracles) & ECMA-262.
// Generates >= 10,000 multi-statement programs across language semantics and
// built-ins, runs them against Aux Engine (`ae_oracle_js`), pinned Chrome for
// Testing (V8), and JavaScriptCore (`jsc` on macOS), re-verifies every
// disagreement in isolated single-program realms, delta-minimizes unexplained
// failures, and exits non-zero if any unexplained difference exists.

import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export interface GeneratedProgram {
  caseId: string;
  family: string;
  statements: string[];
  source: string;
}

export interface JsOutcome {
  outcome: "normal" | "throw" | "engine-error";
  errorClass: string;
  prints: string[];
}

export interface KnownDifference {
  id: string;
  caseId: string;
  sourceSubstring: string;
  engines: string[];
  specCitation: string;
  reason: string;
}

export interface DiscrepancyRecord {
  caseId: string;
  family: string;
  referenceEngine: string;
  originalSource: string;
  minimizedSource: string;
  originalStatementCount: number;
  minimizedStatementCount: number;
  aux: JsOutcome;
  reference: JsOutcome;
  explanationId: string | null;
}

export interface OracleReport {
  schema: "aux-engine/js-differential/1";
  seed: number;
  count: number;
  families: Array<{ family: string; count: number }>;
  engines: string[];
  chromeVersion: string | null;
  negativeControl: boolean;
  totalComparisons: number;
  agreements: number;
  explainedDifferences: DiscrepancyRecord[];
  unexplainedDifferences: DiscrepancyRecord[];
  staleKnownDifferenceIds: string[];
}

interface CliOptions {
  seed: number;
  count: number;
  batchSize: number;
  chromeBatchSize: number;
  auxBin: string;
  chromeBin: string;
  useNodeV8: boolean;
  includeJsc: boolean;
  knownDifferencesPath: string;
  outputPath: string;
  negativeControl: boolean;
  maxMinimize: number;
}

interface BatchEnvelope {
  engine: string;
  payloadBase64: string;
}

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(SCRIPT_DIR, "../..");
const PRELUDE_PATH = join(SCRIPT_DIR, "adapters/oracle-js-prelude.js");
const DEFAULT_KNOWN_PATH = join(SCRIPT_DIR, "known-differences.json");
const DEFAULT_JSC_PATH =
  "/System/Library/Frameworks/JavaScriptCore.framework/Versions/Current/Helpers/jsc";
const CHROME_USER_DATA_PREFIX = "aux-js-oracle-chrome-";

type JsonObj = { [key: string]: JsonItem };
type JsonItem = string | number | boolean | null | undefined | JsonItem[] | JsonObj;

function tagOf(value: JsonItem): string {
  return Object.prototype.toString.call(value);
}

function makeRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
}

function pick<T>(rng: () => number, items: readonly T[]): T {
  const idx = Math.floor(rng() * items.length);
  return items[idx];
}

function intRange(rng: () => number, min: number, max: number): number {
  return min + Math.floor(rng() * (max - min + 1));
}

const NUM_LITERALS = [
  "0",
  "-0",
  "1",
  "-1",
  "2",
  "3",
  "7",
  "15",
  "42",
  "-42",
  "255",
  "0.5",
  "-0.5",
  "1.25",
  "3.7",
  "-3.7",
  "1e16",
  "1e308",
  "2147483647",
  "-2147483648",
  "4294967295",
  "NaN",
  "Infinity",
  "-Infinity",
] as const;

const STR_LITERALS = [
  '""',
  '"a"',
  '"abc"',
  '"  Hello World  "',
  '"foo-bar-baz"',
  '"123"',
  '"0x10"',
  '"3.14px"',
  '"caf\\u00e9"',
  '"a,b,,c"',
  '"\\n\\t "',
  '"\\uD83D\\uDE00"',
  '"XYZ_abc_123"',
] as const;

const ARITH_OPS = ["+", "-", "*", "/", "%", "**"] as const;
const BIT_OPS = ["&", "|", "^", "<<", ">>", ">>>"] as const;
const CMP_OPS = ["==", "===", "!=", "!==", "<", "<=", ">", ">="] as const;

function genArithmeticStmt(rng: () => number): string {
  const kind = intRange(rng, 0, 5);
  const a = pick(rng, NUM_LITERALS);
  const b = pick(rng, NUM_LITERALS);
  if (kind === 0) return `print((${a}) ${pick(rng, ARITH_OPS)} (${b}));`;
  if (kind === 1) return `print((${a}) ${pick(rng, BIT_OPS)} (${b}));`;
  if (kind === 2) return `print((${a}) ${pick(rng, CMP_OPS)} (${b}));`;
  if (kind === 3) return `print(Object.is(${a}, ${b}));`;
  if (kind === 4) return `print(Number.isNaN(${a}), Number.isFinite(${b}), isNaN(${a}), isFinite(${b}));`;
  const radix = pick(rng, [2, 8, 10, 16, 36]);
  return `print(parseInt(${pick(rng, STR_LITERALS)}, ${radix}), parseFloat(${pick(rng, STR_LITERALS)}));`;
}

function genStringStmt(rng: () => number): string {
  const s = pick(rng, STR_LITERALS);
  const t = pick(rng, STR_LITERALS);
  const n1 = intRange(rng, -4, 8);
  const n2 = intRange(rng, -2, 12);
  const kind = intRange(rng, 0, 8);
  if (kind === 0) return `print((${s}).slice(${n1}, ${n2}));`;
  if (kind === 1) return `print((${s}).substring(${n1}, ${n2}));`;
  if (kind === 2) return `print((${s}).toUpperCase(), (${s}).toLowerCase(), (${s}).trim());`;
  if (kind === 3) return `print((${s}).indexOf("a"), (${s}).lastIndexOf("a"), (${s}).includes("b"));`;
  if (kind === 4) return `print((${s}).startsWith("a"), (${s}).endsWith("z"), (${s}).at(${n1}));`;
  if (kind === 5) return `print((${s}).replace("a", "Q"), (${s}).replaceAll("a", "Z"));`;
  if (kind === 6) return `print((${s}).split(",").join("|"), (${s}).repeat(${intRange(rng, 0, 3)}));`;
  if (kind === 7) return `print((${s}).padStart(${intRange(rng, 0, 12)}, "0"), (${s}).padEnd(${intRange(rng, 0, 12)}, "_"));`;
  return `print((${s}).charCodeAt(${intRange(rng, 0, 5)}), (${t}).codePointAt(0), String.fromCharCode(${intRange(rng, 48, 122)}));`;
}

function genArrayExpr(rng: () => number): string {
  const len = intRange(rng, 0, 5);
  const parts: string[] = [];
  for (let i = 0; i < len; i += 1) {
    if (rng() < 0.1) parts.push("");
    else parts.push(String(intRange(rng, -10, 20)));
  }
  return `[${parts.join(", ")}]`;
}

function genArrayStmt(rng: () => number): string {
  const arr = genArrayExpr(rng);
  const kind = intRange(rng, 0, 9);
  if (kind === 0) return `print(${arr}.map(function(x){ return x * 2 + 1; }).join(","));`;
  if (kind === 1) return `print(${arr}.filter(function(x){ return x > 0; }).join(","));`;
  if (kind === 2) return `print(${arr}.reduce(function(a, b){ return a + b; }, ${intRange(rng, -5, 5)}));`;
  if (kind === 3) return `print(${arr}.reduceRight(function(a, b){ return a - b; }, 0));`;
  if (kind === 4) return `print(${arr}.every(function(x){ return x >= -10; }), ${arr}.some(function(x){ return x > 5; }));`;
  if (kind === 5) return `print(${arr}.sort(function(a, b){ return b - a; }).join(","));`;
  if (kind === 6) return `var __a = ${arr}; __a.push(${intRange(rng, 1, 9)}); print(__a.shift(), __a.pop(), __a.join(":"));`;
  if (kind === 7) return `print([1, [2, [3, 4]]].flat(${intRange(rng, 0, 3)}).join(","));`;
  if (kind === 8) return `print(${arr}.slice(${intRange(rng, -3, 3)}, ${intRange(rng, -1, 5)}).join(","));`;
  return `print(Array.from("abcd", function(c, i){ return c + i; }).join(","), Array.isArray(${arr}));`;
}

function genObjectStmt(rng: () => number): string {
  const a = intRange(rng, -5, 10);
  const b = intRange(rng, -5, 10);
  const kind = intRange(rng, 0, 6);
  if (kind === 0) return `var __o = { a: ${a}, b: ${b}, c: "x" }; print(Object.keys(__o).join(","), Object.values(__o).join(","));`;
  if (kind === 1) return `print(Object.entries({ x: ${a}, y: ${b} }).map(function(p){ return p[0] + "=" + p[1]; }).join(","));`;
  if (kind === 2) return `print(Object.fromEntries([["k", ${a}], ["m", ${b}]]).m);`;
  if (kind === 3) return `var __d = Object.assign({ a: 1 }, { b: ${a} }, { a: ${b} }); print(__d.a, __d.b);`;
  if (kind === 4) return `var __p = { z: ${a} }; var __c = Object.create(__p); __c.w = ${b}; print(__c.z, Object.hasOwn(__c, "z"), Object.hasOwn(__c, "w"));`;
  if (kind === 5) return `var __g = { get v(){ return ${a} * 2; } }; print(__g.v, Object.getOwnPropertyDescriptor(__g, "v").enumerable);`;
  return `var __f = Object.freeze({ n: ${a} }); print(Object.isFrozen(__f), __f.n);`;
}

function genClosureControlStmt(rng: () => number): string {
  const a = intRange(rng, 0, 8);
  const b = intRange(rng, 1, 6);
  const kind = intRange(rng, 0, 6);
  if (kind === 0) return `print((function(x, y){ var s = 0; for (var i = 0; i < y; i++) s += x + i; return s; })(${a}, ${b}));`;
  if (kind === 1) return `var __fn = function(x){ return function(y){ return x * y + 1; }; }; print(__fn(${a})(${b}));`;
  if (kind === 2) return `var __def = function(x, y = ${b}){ return x + y; }; print(__def(${a}), __def(${a}, 10));`;
  if (kind === 3) return `var __sw = 0; switch (${a % 4}) { case 0: __sw += 1; case 1: __sw += 2; break; default: __sw = 9; } print(__sw);`;
  if (kind === 4) return `class __B { constructor(x){ this.x = x; } v(){ return this.x + 1; } } class __S extends __B { v(){ return super.v() * 2; } } print(new __S(${a}).v());`;
  if (kind === 5) return `function* __gen(n){ for (var i = 0; i < n; i++) yield i * 2; } print(Array.from(__gen(${b})).join(","));`;
  return `var __t = ""; try { if (${a} % 2 === 0) throw new TypeError("e"); __t = "ok"; } catch (e) { __t = e.name; } finally { __t += "!"; } print(__t);`;
}

function genMathJsonStmt(rng: () => number): string {
  const x = pick(rng, NUM_LITERALS);
  const y = pick(rng, NUM_LITERALS);
  const kind = intRange(rng, 0, 5);
  if (kind === 0) return `print(Math.floor(${x}), Math.ceil(${x}), Math.round(${x}), Math.trunc(${x}));`;
  if (kind === 1) return `print(Math.abs(${x}), Math.sign(${x}), Math.clz32(${x}), Math.imul(${x}, ${y}));`;
  if (kind === 2) return `print(Math.min(${x}, ${y}), Math.max(${x}, ${y}), Math.fround(${x}));`;
  if (kind === 3) return `print(JSON.stringify({ a: ${intRange(rng, -5, 5)}, b: [${intRange(rng, 0, 9)}, null, true, "q"] }));`;
  if (kind === 4) return `print(JSON.parse('{"n":${intRange(rng, 1, 99)},"s":"hi"}').n);`;
  return `print(JSON.stringify(${pick(rng, ["undefined", "NaN", "Infinity", "-0", "null", "true"])}));`;
}

function genRegexCollectionStmt(rng: () => number): string {
  const kind = intRange(rng, 0, 6);
  const a = intRange(rng, -5, 10);
  const b = intRange(rng, -5, 10);
  if (kind === 0) return `print(/([a-z]+)(\\d+)/i.exec("Abc42") ? "hit" : "miss", /a.b/s.test("a\\nb"));`;
  if (kind === 1) return `print("a1b2c3".replace(/\\d/g, function(m){ return Number(m) + ${a}; }));`;
  if (kind === 2) return `var __m = new Map([[1, "a"], ["b", ${a}]]); __m.set(NaN, "nan"); print(__m.get(NaN), __m.size, __m.has("b"));`;
  if (kind === 3) return `var __st = new Set([${a}, ${b}, -0, 0, NaN, NaN]); print(__st.size, __st.has(0));`;
  if (kind === 4) return `var __u = new Uint8Array([${intRange(rng, 0, 300)}, ${intRange(rng, 0, 300)}, ${intRange(rng, 0, 300)}]); print(__u[0], __u[1], __u[2], __u.byteLength);`;
  if (kind === 5) return `var __bi = BigInt(${a}) * BigInt(1000000) + BigInt(${b}); print(__bi, BigInt.asUintN(8, __bi));`;
  return `print(new Date(Date.UTC(2026, ${intRange(rng, 0, 11)}, ${intRange(rng, 1, 28)}, ${intRange(rng, 0, 23)}, 0, 0)).toISOString());`;
}

function genBuiltinEdgeStmt(rng: () => number): string {
  const kind = intRange(rng, 0, 4);
  if (kind === 0) return `print(Symbol.keyFor(Symbol.for("aux-${intRange(rng, 1, 20)}")));`;
  if (kind === 1) return `var __p = Promise.resolve(${intRange(rng, 1, 99)}); print(typeof __p.then, __p instanceof Promise);`;
  if (kind === 2) return `var __dv = new DataView(new ArrayBuffer(8)); __dv.setInt32(0, ${intRange(rng, -100000, 100000)}, true); print(__dv.getInt32(0, true), __dv.getUint8(0));`;
  if (kind === 3) return `print((${intRange(rng, -50, 50)}).toString(${pick(rng, [2, 8, 10, 16])}), (${intRange(rng, 1, 999)} / 7).toFixed(${intRange(rng, 0, 4)}));`;
  return `print(decodeURIComponent(encodeURIComponent(${pick(rng, STR_LITERALS)})));`;
}

const FAMILIES: ReadonlyArray<{ name: string; gen: (rng: () => number) => string }> = [
  { name: "arithmetic-coercion", gen: genArithmeticStmt },
  { name: "strings-unicode", gen: genStringStmt },
  { name: "arrays-hof", gen: genArrayStmt },
  { name: "objects-descriptors", gen: genObjectStmt },
  { name: "closures-classes-control", gen: genClosureControlStmt },
  { name: "math-json", gen: genMathJsonStmt },
  { name: "regex-collections-bigint-date", gen: genRegexCollectionStmt },
  { name: "symbol-promise-dataview-uri", gen: genBuiltinEdgeStmt },
];

export function generatePrograms(seed: number, count: number): GeneratedProgram[] {
  const rng = makeRng(seed);
  const programs: GeneratedProgram[] = [];
  for (let i = 0; i < count; i += 1) {
    const primary = FAMILIES[i % FAMILIES.length];
    const stmtCount = intRange(rng, 3, 6);
    const statements: string[] = [];
    for (let s = 0; s < stmtCount; s += 1) {
      // Mix primary family with cross-family statements so minimization has real work.
      const fam = s === 0 || rng() < 0.65 ? primary : pick(rng, FAMILIES);
      statements.push(fam.gen(rng));
    }
    programs.push({
      caseId: `js-${String(i).padStart(6, "0")}`,
      family: primary.name,
      statements,
      source: statements.join("\n"),
    });
  }
  return programs;
}

function buildBatchScript(sources: readonly string[], injectBuiltinBug: boolean): string {
  const bugHook = injectBuiltinBug
    ? `var __seededFloor = Math.floor; Math.floor = function(v){ return v === 3.7 ? 999 : __seededFloor(v); };\n`
    : "";
  const encoded = JSON.stringify(sources);
  // Avoid raw `</script>` sequences inside embedded HTML scripts.
  const safeJson = encoded.replaceAll("<", "\\u003c");
  return [
    "(function(){",
    "var origJson = JSON.stringify;",
    "var origNorm = __oracleNormalize;",
    "var cases = " + safeJson + ";",
    bugHook + "var results = [];",
    "for (var i = 0; i < cases.length; i++) {",
    "  var out = [];",
    "  var savedPrint = globalThis.print;",
    "  globalThis.print = function(){",
    "    for (var j = 0; j < arguments.length; j++) { out.push(origNorm(arguments[j])); }",
    "  };",
    "  try {",
    '    (new Function(cases[i]))();',
    '    results.push({ o: "normal", e: "", p: out });',
    "  } catch (err) {",
    '    var cls = err && err.constructor ? err.constructor.name : "non-error-throw";',
    '    results.push({ o: "throw", e: cls, p: out });',
    "  } finally {",
    "    globalThis.print = savedPrint;",
    "  }",
    "}",
    "print(origJson(results));",
    "})();",
  ].join("\n");
}

function isStringField(val: JsonItem): val is string {
  return tagOf(val) === "[object String]";
}

function isNumberField(val: JsonItem): val is number {
  return tagOf(val) === "[object Number]";
}

function parseJsonStringArray(text: string, context: string): string[] {
  // SAFETY: JSON.parse validates syntax; tag check below narrows every element.
  const parsed = JSON.parse(text) as JsonItem[];
  if (!Array.isArray(parsed)) throw new Error(`${context} must be a JSON array`);
  const out: string[] = [];
  for (const item of parsed) {
    if (!isStringField(item)) throw new Error(`${context} elements must be strings`);
    out.push(item);
  }
  return out;
}

function parseOutcomeObject(
  raw: { o?: string; e?: string; p?: JsonItem[] },
  context: string,
): JsOutcome {
  if (!isStringField(raw.o) || !isStringField(raw.e) || !Array.isArray(raw.p)) {
    throw new Error(`${context} has invalid outcome shape`);
  }
  const outcome =
    raw.o === "normal" || raw.o === "throw" || raw.o === "engine-error" ? raw.o : "engine-error";
  const prints: string[] = [];
  for (const item of raw.p) {
    if (!isStringField(item)) throw new Error(`${context} print entry must be a string`);
    prints.push(item);
  }
  return { outcome, errorClass: raw.e, prints };
}

function parseBatchResults(jsonText: string, expectedLen: number, engine: string): JsOutcome[] {
  // SAFETY: validated immediately below by Array.isArray and parseOutcomeObject.
  const parsed = JSON.parse(jsonText) as Array<{
    o?: string;
    e?: string;
    p?: JsonItem[];
  }>;
  if (!Array.isArray(parsed) || parsed.length !== expectedLen) {
    throw new Error(
      `${engine} batch returned ${Array.isArray(parsed) ? parsed.length : "non-array"} results, expected ${expectedLen}`,
    );
  }
  return parsed.map((item, idx) => parseOutcomeObject(item, `${engine}[${idx}]`));
}

function parseSingleEnvelope(stdout: string, engine: string): JsOutcome {
  // SAFETY: envelope fields checked immediately with tagOf.
  const env = JSON.parse(stdout.trim()) as BatchEnvelope;
  if (!isStringField(env.payloadBase64)) {
    throw new Error(`${engine} adapter missing payloadBase64`);
  }
  const payload = Buffer.from(env.payloadBase64, "base64").toString("utf8");
  // SAFETY: fields checked immediately below.
  const parsed = JSON.parse(payload) as {
    outcome?: string;
    errorClass?: string;
    prints?: JsonItem[];
  };
  if (!isStringField(parsed.outcome) || !isStringField(parsed.errorClass) || !Array.isArray(parsed.prints)) {
    throw new Error(`${engine} single payload has invalid structure`);
  }
  const outcome =
    parsed.outcome === "normal" || parsed.outcome === "throw" || parsed.outcome === "engine-error"
      ? parsed.outcome
      : "engine-error";
  return {
    outcome,
    errorClass: parsed.errorClass,
    prints: parseJsonStringArray(JSON.stringify(parsed.prints), `${engine}.prints`),
  };
}

function unwrapBatchPrint(single: JsOutcome, engine: string): string {
  if (single.outcome !== "normal" || single.prints.length !== 1) {
    throw new Error(`${engine} batch failed: ${single.outcome} ${single.errorClass}`);
  }
  // ae_oracle_js returns __oracleNormalize(str) which is JSON.stringify(str).
  const raw = single.prints[0];
  if (raw.startsWith('"')) {
    // SAFETY: validated immediately as string.
    const inner = JSON.parse(raw) as string;
    if (isStringField(inner)) return inner;
  }
  return raw;
}

function runAuxBatch(
  auxBin: string,
  tempDir: string,
  sources: readonly string[],
  injectBuiltinBug: boolean,
): JsOutcome[] {
  const specPath = join(tempDir, "aux-batch.json");
  writeFileSync(
    specPath,
    JSON.stringify({
      caseId: "batch",
      kind: "js-completion",
      source: buildBatchScript(sources, injectBuiltinBug),
    }),
  );
  const res = spawnSync(auxBin, [specPath, PRELUDE_PATH], {
    encoding: "utf8",
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
  });
  if (res.status !== 0) {
    throw new Error(`ae_oracle_js exited ${res.status}: ${(res.stderr || "").trim()}`);
  }
  const outer = parseSingleEnvelope(res.stdout, "aux");
  return parseBatchResults(unwrapBatchPrint(outer, "aux"), sources.length, "aux");
}

function runAuxSingle(
  auxBin: string,
  tempDir: string,
  source: string,
  injectBuiltinBug: boolean,
): JsOutcome {
  const hook = injectBuiltinBug
    ? `var __seededFloor = Math.floor; Math.floor = function(v){ return v === 3.7 ? 999 : __seededFloor(v); };\n`
    : "";
  const patchedSource = `${hook}var __savedP = globalThis.print; globalThis.print = function(){ for (var j = 0; j < arguments.length; j++) __savedP(arguments[j]); };\n${source}`;
  const specPath = join(tempDir, "aux-single.json");
  writeFileSync(
    specPath,
    JSON.stringify({ caseId: "single", kind: "js-completion", source: patchedSource }),
  );
  const res = spawnSync(auxBin, [specPath, PRELUDE_PATH], {
    encoding: "utf8",
    timeout: 15_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (res.status !== 0) {
    return { outcome: "engine-error", errorClass: `exit-${res.status}`, prints: [] };
  }
  return parseSingleEnvelope(res.stdout, "aux");
}

function runJscBatch(tempDir: string, sources: readonly string[], jscPath: string): JsOutcome[] {
  const prelude = readFileSync(PRELUDE_PATH, "utf8");
  const scriptPath = join(tempDir, "jsc-batch.js");
  writeFileSync(
    scriptPath,
    `${prelude}\nglobalThis.print = __oracleEmit;\n${buildBatchScript(sources, false)}\n`,
  );
  const res = spawnSync(jscPath, [scriptPath], {
    encoding: "utf8",
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
  });
  if (res.status !== 0) {
    throw new Error(`jsc exited ${res.status}: ${(res.stderr || "").trim()}`);
  }
  const lines = res.stdout.trim().split("\n");
  return parseBatchResults(lines[lines.length - 1], sources.length, "javascriptcore");
}

function runNodeV8Batch(tempDir: string, sources: readonly string[]): JsOutcome[] {
  const prelude = readFileSync(PRELUDE_PATH, "utf8");
  const scriptPath = join(tempDir, "node-v8-batch.js");
  writeFileSync(
    scriptPath,
    `globalThis.print = function(v){ console.log(v); };\n${prelude}\nvar __oracleEmit = console.log;\nglobalThis.print = __oracleEmit;\n${buildBatchScript(sources, false)}\n`,
  );
  const res = spawnSync("node", [scriptPath], {
    encoding: "utf8",
    timeout: 60_000,
    maxBuffer: 64 * 1024 * 1024,
  });
  if (res.status !== 0) {
    throw new Error(`node exited ${res.status}: ${(res.stderr || "").trim()}`);
  }
  const lines = res.stdout.trim().split("\n");
  return parseBatchResults(lines[lines.length - 1], sources.length, "node-v8");
}

function runChromeBatch(chromeBin: string, tempDir: string, sources: readonly string[]): JsOutcome[] {
  const prelude = readFileSync(PRELUDE_PATH, "utf8");
  const profileDir = mkdtempSync(join(tempDir, CHROME_USER_DATA_PREFIX));
  const htmlPath = join(tempDir, "chrome-batch.html");
  const runnerJs = [
    prelude,
    "var __captured = '';",
    "globalThis.print = function(v){ __captured = String(v); };",
    buildBatchScript(sources, false),
    "var __bytes = new TextEncoder().encode(__captured);",
    "var __bin = '';",
    "for (var __i = 0; __i < __bytes.length; __i += 0x8000) {",
    "  __bin += String.fromCharCode.apply(null, __bytes.subarray(__i, __i + 0x8000));",
    "}",
    'document.getElementById("out").textContent = btoa(__bin);',
  ]
    .join("\n")
    .replaceAll("</script", "<\\/script");
  writeFileSync(
    htmlPath,
    `<!doctype html><meta charset="utf-8"><pre id="out"></pre><script>${runnerJs}</script>`,
  );
  try {
    const res = spawnSync(
      chromeBin,
      [
        "--headless=new",
        "--disable-gpu",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        `--user-data-dir=${profileDir}`,
        "--virtual-time-budget=30000",
        "--dump-dom",
        `file://${htmlPath}`,
      ],
      {
        encoding: "utf8",
        timeout: 90_000,
        maxBuffer: 64 * 1024 * 1024,
      },
    );
    if (res.status !== 0) {
      throw new Error(`chrome exited ${res.status}: ${(res.stderr || "").slice(0, 300)}`);
    }
    const match = res.stdout.match(/<pre id="out">([^<]+)<\/pre>/);
    if (!match) {
      throw new Error("chrome --dump-dom output did not contain <pre id=\"out\"> payload");
    }
    const decoded = Buffer.from(match[1], "base64").toString("utf8");
    return parseBatchResults(decoded, sources.length, "chrome-v8");
  } finally {
    rmSync(profileDir, { recursive: true, force: true });
  }
}

function runSingleReference(
  engine: string,
  chromeBin: string,
  tempDir: string,
  source: string,
): JsOutcome {
  if (engine === "chrome-v8") return runChromeBatch(chromeBin, tempDir, [source])[0];
  if (engine === "node-v8") return runNodeV8Batch(tempDir, [source])[0];
  return runJscBatch(tempDir, [source], DEFAULT_JSC_PATH)[0];
}

function outcomesEqual(a: JsOutcome, b: JsOutcome): boolean {
  if (a.outcome !== b.outcome || a.errorClass !== b.errorClass) return false;
  if (a.prints.length !== b.prints.length) return false;
  for (let i = 0; i < a.prints.length; i += 1) {
    if (a.prints[i] !== b.prints[i]) return false;
  }
  return true;
}

export function deltaMinimize(
  statements: readonly string[],
  stillFails: (subset: string[]) => boolean,
): string[] {
  let current = [...statements];
  if (current.length <= 1 || !stillFails(current)) return current;
  let granularity = 2;
  while (current.length >= 2) {
    const chunkSize = Math.ceil(current.length / granularity);
    let reduced = false;
    for (let start = 0; start < current.length; start += chunkSize) {
      const end = Math.min(start + chunkSize, current.length);
      const candidate = [...current.slice(0, start), ...current.slice(end)];
      if (candidate.length > 0 && stillFails(candidate)) {
        current = candidate;
        granularity = Math.max(granularity - 1, 2);
        reduced = true;
        break;
      }
    }
    if (!reduced) {
      if (granularity >= current.length) break;
      granularity = Math.min(granularity * 2, current.length);
    }
  }
  return current;
}

export function loadKnownDifferences(filePath: string): KnownDifference[] {
  // SAFETY: every entry and field is validated explicitly below.
  const parsed = JSON.parse(readFileSync(filePath, "utf8")) as Array<{
    id?: string;
    caseId?: string;
    sourceSubstring?: string;
    engines?: JsonItem[];
    specCitation?: string;
    reason?: string;
  }>;
  if (!Array.isArray(parsed)) throw new Error(`${filePath} must contain a JSON array`);
  const ids = new Set<string>();
  const out: KnownDifference[] = [];
  for (const item of parsed) {
    if (!isStringField(item.id) || item.id.trim().length === 0 || ids.has(item.id)) {
      throw new Error(`known-differences entry has missing or duplicate id`);
    }
    ids.add(item.id);
    const caseId = isStringField(item.caseId) ? item.caseId : "";
    if (!isStringField(item.sourceSubstring)) {
      throw new Error(`known-differences '${item.id}' missing sourceSubstring`);
    }
    const snippet = item.sourceSubstring.trim();
    if (snippet.length < 3 || snippet === "*" || snippet === "any" || snippet === "all") {
      throw new Error(`known-differences '${item.id}' sourceSubstring is too broad`);
    }
    const engines = parseJsonStringArray(JSON.stringify(item.engines ?? []), `${item.id}.engines`);
    if (engines.length === 0) throw new Error(`known-differences '${item.id}' has empty engines`);
    if (!isStringField(item.specCitation) || item.specCitation.trim().length === 0) {
      throw new Error(`known-differences '${item.id}' missing specCitation`);
    }
    if (!isStringField(item.reason) || item.reason.trim().length === 0) {
      throw new Error(`known-differences '${item.id}' missing reason`);
    }
    out.push({
      id: item.id,
      caseId,
      sourceSubstring: item.sourceSubstring,
      engines,
      specCitation: item.specCitation,
      reason: item.reason,
    });
  }
  return out;
}

function findExplanation(
  known: readonly KnownDifference[],
  engine: string,
  caseId: string,
  source: string,
): KnownDifference | null {
  for (const entry of known) {
    if (!entry.engines.includes(engine)) continue;
    if (entry.caseId.length > 0 && entry.caseId !== caseId) continue;
    if (source.includes(entry.sourceSubstring)) return entry;
  }
  return null;
}

function detectChromeBinary(explicit: string): string {
  if (explicit.length > 0) return explicit;
  const corporaRoot = process.env.AUX_CORPORA_DIR || join(REPO_ROOT, ".corpora");
  const base = join(corporaRoot, "oracles/chrome-for-testing/160.0.8195.7");
  const candidates = [
    join(base, "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
    join(base, "chrome-linux64/chrome"),
    join(base, "chrome-linux-arm64/chrome"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  return "";
}

function detectAuxBinary(explicit: string): string {
  if (explicit.length > 0) return explicit;
  const targetDir = process.env.CARGO_TARGET_DIR || join(REPO_ROOT, "target");
  const rel = join(targetDir, "release/ae_oracle_js");
  if (existsSync(rel)) return rel;
  const dbg = join(targetDir, "debug/ae_oracle_js");
  if (existsSync(dbg)) return dbg;
  throw new Error(`ae_oracle_js not found under ${targetDir} (pass --aux-bin <path>)`);
}

function parsePositiveInt(raw: string, flag: string): number {
  const value = Number.parseInt(raw, 10);
  if (!isNumberField(value) || !Number.isFinite(value) || value <= 0) {
    throw new Error(`${flag} must be a positive integer, got '${raw}'`);
  }
  return value;
}

function parseCli(argv: string[]): CliOptions {
  const opts: CliOptions = {
    seed: 20261222,
    count: 10_000,
    batchSize: 200,
    chromeBatchSize: 2_000,
    auxBin: "",
    chromeBin: "",
    useNodeV8: false,
    includeJsc: process.platform === "darwin" && existsSync(DEFAULT_JSC_PATH),
    knownDifferencesPath: DEFAULT_KNOWN_PATH,
    outputPath: "",
    negativeControl: false,
    maxMinimize: 25,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === "--negative-control") {
      opts.negativeControl = true;
      continue;
    }
    if (flag === "--use-node-v8") {
      opts.useNodeV8 = true;
      continue;
    }
    if (flag === "--no-jsc") {
      opts.includeJsc = false;
      continue;
    }
    const value = argv[i + 1];
    if (value === undefined) throw new Error(`missing value for ${flag}`);
    i += 1;
    if (flag === "--seed") opts.seed = parsePositiveInt(value, flag);
    else if (flag === "--count") opts.count = parsePositiveInt(value, flag);
    else if (flag === "--batch-size") opts.batchSize = parsePositiveInt(value, flag);
    else if (flag === "--chrome-batch-size") opts.chromeBatchSize = parsePositiveInt(value, flag);
    else if (flag === "--aux-bin") opts.auxBin = value;
    else if (flag === "--chrome-bin") opts.chromeBin = value;
    else if (flag === "--known-differences") opts.knownDifferencesPath = value;
    else if (flag === "--output") opts.outputPath = value;
    else if (flag === "--max-minimize") opts.maxMinimize = parsePositiveInt(value, flag);
    else throw new Error(`unsupported flag '${flag}'`);
  }
  return opts;
}

function readChromeVersion(chromeBin: string): string | null {
  if (chromeBin.length === 0) return null;
  const res = spawnSync(chromeBin, ["--version"], { encoding: "utf8", timeout: 10_000 });
  if (res.status !== 0) return null;
  return res.stdout.trim() || null;
}

export function runOracle(opts: CliOptions): OracleReport {
  const auxBin = detectAuxBinary(opts.auxBin);
  const chromeBin = opts.useNodeV8 ? "" : detectChromeBinary(opts.chromeBin);
  if (!opts.useNodeV8 && chromeBin.length === 0) {
    throw new Error(
      "pinned Chrome for Testing binary not found (set AUX_CORPORA_DIR, pass --chrome-bin, or pass --use-node-v8)",
    );
  }
  const refEngine = opts.useNodeV8 ? "node-v8" : "chrome-v8";
  const engines = [refEngine];
  if (opts.includeJsc) {
    if (!existsSync(DEFAULT_JSC_PATH)) {
      throw new Error(`jsc not found at ${DEFAULT_JSC_PATH}`);
    }
    engines.push("javascriptcore");
  }
  const known = opts.negativeControl ? [] : loadKnownDifferences(opts.knownDifferencesPath);
  const programs = generatePrograms(opts.seed, opts.count);
  if (opts.negativeControl) {
    // Guarantee at least one multi-statement program exercises the seeded Math.floor(3.7) bug.
    programs[0] = {
      caseId: "negctl-000000",
      family: "math-json",
      statements: [
        "print(1 + 2);",
        'print("ok".toUpperCase());',
        "print(Math.floor(3.7));",
        "print([1, 2, 3].join('-'));",
        "print(Object.keys({a: 1, b: 2}).length);",
      ],
      source: [
        "print(1 + 2);",
        'print("ok".toUpperCase());',
        "print(Math.floor(3.7));",
        "print([1, 2, 3].join('-'));",
        "print(Object.keys({a: 1, b: 2}).length);",
      ].join("\n"),
    };
  }

  const tempDir = mkdtempSync(join(tmpdir(), "aux-js-diff-"));
  try {
    const auxOutcomes: JsOutcome[] = [];
    for (let start = 0; start < programs.length; start += opts.batchSize) {
      const slice = programs.slice(start, start + opts.batchSize).map((p) => p.source);
      auxOutcomes.push(...runAuxBatch(auxBin, tempDir, slice, opts.negativeControl));
    }

    const refResults = new Map<string, JsOutcome[]>();
    if (opts.useNodeV8) {
      const list: JsOutcome[] = [];
      for (let start = 0; start < programs.length; start += opts.chromeBatchSize) {
        list.push(...runNodeV8Batch(tempDir, programs.slice(start, start + opts.chromeBatchSize).map((p) => p.source)));
      }
      refResults.set(refEngine, list);
    } else {
      const list: JsOutcome[] = [];
      for (let start = 0; start < programs.length; start += opts.chromeBatchSize) {
        list.push(...runChromeBatch(chromeBin, tempDir, programs.slice(start, start + opts.chromeBatchSize).map((p) => p.source)));
      }
      refResults.set(refEngine, list);
    }
    if (opts.includeJsc) {
      const list: JsOutcome[] = [];
      for (let start = 0; start < programs.length; start += opts.chromeBatchSize) {
        list.push(...runJscBatch(tempDir, programs.slice(start, start + opts.chromeBatchSize).map((p) => p.source), DEFAULT_JSC_PATH));
      }
      refResults.set("javascriptcore", list);
    }

    const familyCounts = new Map<string, number>();
    for (const p of programs) familyCounts.set(p.family, (familyCounts.get(p.family) ?? 0) + 1);

    const matchedKnownIds = new Set<string>();
    const explainedDifferences: DiscrepancyRecord[] = [];
    const unexplainedDifferences: DiscrepancyRecord[] = [];
    let totalComparisons = 0;
    let agreements = 0;

    for (const engine of engines) {
      const outcomes = refResults.get(engine);
      if (!outcomes) throw new Error(`missing results for ${engine}`);
      for (let i = 0; i < programs.length; i += 1) {
        totalComparisons += 1;
        const prog = programs[i];
        if (outcomesEqual(auxOutcomes[i], outcomes[i])) {
          agreements += 1;
          continue;
        }
        // Re-verify in isolated single-program mode to rule out cross-case pollution.
        const isolatedAux = runAuxSingle(auxBin, tempDir, prog.source, opts.negativeControl);
        const isolatedRef = runSingleReference(engine, chromeBin, tempDir, prog.source);
        if (outcomesEqual(isolatedAux, isolatedRef)) {
          agreements += 1;
          continue;
        }
        const match = findExplanation(known, engine, prog.caseId, prog.source);
        let minimized = prog.statements;
        if (!match && unexplainedDifferences.length < opts.maxMinimize) {
          minimized = deltaMinimize(prog.statements, (subset) => {
            const subSrc = subset.join("\n");
            const subAux = runAuxSingle(auxBin, tempDir, subSrc, opts.negativeControl);
            const subRef = runSingleReference(engine, chromeBin, tempDir, subSrc);
            return !outcomesEqual(subAux, subRef);
          });
        }
        const record: DiscrepancyRecord = {
          caseId: prog.caseId,
          family: prog.family,
          referenceEngine: engine,
          originalSource: prog.source,
          minimizedSource: minimized.join("\n"),
          originalStatementCount: prog.statements.length,
          minimizedStatementCount: minimized.length,
          aux: isolatedAux,
          reference: isolatedRef,
          explanationId: match ? match.id : null,
        };
        if (match) {
          matchedKnownIds.add(match.id);
          explainedDifferences.push(record);
        } else {
          unexplainedDifferences.push(record);
        }
      }
    }

    const staleKnownDifferenceIds = known
      .filter((entry) => !matchedKnownIds.has(entry.id))
      .map((entry) => entry.id);

    return {
      schema: "aux-engine/js-differential/1",
      seed: opts.seed,
      count: programs.length,
      families: Array.from(familyCounts.entries()).map(([family, count]) => ({ family, count })),
      engines,
      chromeVersion: readChromeVersion(chromeBin),
      negativeControl: opts.negativeControl,
      totalComparisons,
      agreements,
      explainedDifferences,
      unexplainedDifferences,
      staleKnownDifferenceIds,
    };
  } finally {
    rmSync(tempDir, { recursive: true, force: true });
  }
}

function main(): void {
  const opts = parseCli(process.argv.slice(2));
  const report = runOracle(opts);
  const rendered = `${JSON.stringify(report, null, 2)}\n`;
  if (opts.outputPath.length > 0) writeFileSync(opts.outputPath, rendered);
  process.stdout.write(
    `js-differential: count=${report.count} comparisons=${report.totalComparisons} agreements=${report.agreements} explained=${report.explainedDifferences.length} unexplained=${report.unexplainedDifferences.length} staleKnown=${report.staleKnownDifferenceIds.length} chrome=${report.chromeVersion ?? "none"}\n`,
  );
  if (opts.negativeControl) {
    const negctl = report.unexplainedDifferences.find((d) => d.caseId === "negctl-000000");
    if (!negctl || negctl.minimizedStatementCount >= negctl.originalStatementCount) {
      throw new Error(
        "negative control failed: seeded Math.floor(3.7) bug was not caught and minimized",
      );
    }
    process.stdout.write(
      `PASS: negative control caught & minimized ${negctl.originalStatementCount} -> ${negctl.minimizedStatementCount} statement(s): ${negctl.minimizedSource}\n`,
    );
    return;
  }
  if (report.unexplainedDifferences.length > 0) {
    process.stderr.write(
      `error: ${report.unexplainedDifferences.length} unexplained JS differential mismatch(es); first minimized reproducer:\n${report.unexplainedDifferences[0].minimizedSource}\n`,
    );
    process.exitCode = 2;
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    main();
  } catch (error) {
    const message = error instanceof Error ? error.message : "js-differential failed";
    process.stderr.write(`js-differential: ${message}\n`);
    process.exitCode = 1;
  }
}
