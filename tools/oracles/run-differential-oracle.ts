import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { delimiter, join, resolve } from "node:path";

import {
  makeCorpus,
  makeCounts,
  makeSelection,
  nowRfc3339Utc,
  probeGit,
  writeReceiptForFile,
} from "../evidence/receipt.ts";

type JsonObject = { [key: string]: JsonValue };
type JsonValue = null | boolean | number | string | JsonValue[] | JsonObject;

type OracleKind =
  | "pixel-rgba8"
  | "layout-geometry"
  | "accessibility-tree"
  | "network-decision"
  | "js-completion"
  | "webrtc-behavior";

interface CliConfig {
  caseId: string;
  kind: OracleKind;
  inputPath: string;
  outputPath: string;
  auxCommand: string;
  references: ReferenceCommand[];
}

interface ReferenceCommand {
  engine: string;
  executable: string;
}

interface OracleOutput {
  engine: string;
  caseId: string;
  kind: OracleKind;
  width: number | null;
  height: number | null;
  bytes: Buffer;
}

interface CommandResult {
  status: number;
  stdout: Buffer;
  stderr: Buffer;
}

interface ComparisonRow {
  referenceEngine: string;
  agreement: boolean;
  maxChannelDelta: number;
  mismatchCount: number;
  detail: string;
}

const VALID_KINDS = new Set<string>([
  "pixel-rgba8",
  "layout-geometry",
  "accessibility-tree",
  "network-decision",
  "js-completion",
  "webrtc-behavior",
]);

function tagOf(value: JsonValue): string {
  return Object.prototype.toString.call(value);
}

function asObject(value: JsonValue, context: string): JsonObject {
  if (tagOf(value) !== "[object Object]") throw new Error(`${context} must be an object`);
  // SAFETY: the preceding exact object tag check establishes the object shape invariant.
  return value as JsonObject;
}

function asString(value: JsonValue | null, context: string): string {
  if (value === null || tagOf(value) !== "[object String]") {
    throw new Error(`${context} must be a string`);
  }
  // SAFETY: the preceding exact string tag check establishes the string invariant.
  return value as string;
}

function asNumber(value: JsonValue | null, context: string): number {
  if (value === null || tagOf(value) !== "[object Number]" || !Number.isFinite(value)) {
    throw new Error(`${context} must be a finite number`);
  }
  // SAFETY: the preceding exact number tag and finiteness checks establish the number invariant.
  return value as number;
}

function parseJsonValue(text: string, context: string): JsonValue {
  let parsed: JsonValue;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    const message = error instanceof Error ? error.message : "invalid JSON";
    throw new Error(`${context}: ${message}`, { cause: error });
  }
  validateJsonValue(parsed, context);
  return parsed;
}

function validateJsonValue(value: JsonValue, context: string): void {
  const tag = tagOf(value);
  if (value === null || tag === "[object Boolean]" || tag === "[object String]") return;
  if (tag === "[object Number]") {
    // SAFETY: the preceding exact number tag check establishes the numeric invariant.
    if (!Number.isFinite(value as number)) throw new Error(`${context} contains a non-finite number`);
    return;
  }
  if (Array.isArray(value)) {
    for (const item of value) validateJsonValue(item, context);
    return;
  }
  if (tag === "[object Object]") {
    for (const entry of Object.values(value)) validateJsonValue(entry, context);
    return;
  }
  throw new Error(`${context} contains a non-JSON value`);
}

function requiredField(object: JsonObject, key: string, context: string): JsonValue {
  const value = object[key];
  if (value === undefined) throw new Error(`${context} missing field '${key}'`);
  return value;
}

function parseOracleOutput(text: string, context: string): OracleOutput {
  const root = asObject(parseJsonValue(text, context), context);
  const kindText = asString(requiredField(root, "kind", context), `${context}.kind`);
  requireOracleKind(kindText, `${context}.kind`);
  const widthValue = root.width;
  const heightValue = root.height;
  const width = widthValue === null || widthValue === undefined ? null : asNumber(widthValue, `${context}.width`);
  const height = heightValue === null || heightValue === undefined ? null : asNumber(heightValue, `${context}.height`);
  const base64 = asString(requiredField(root, "payloadBase64", context), `${context}.payloadBase64`);
  if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(base64)) {
    throw new Error(`${context}.payloadBase64 is not canonical padded base64`);
  }
  const bytes = Buffer.from(base64, "base64");
  if (bytes.toString("base64") !== base64) throw new Error(`${context}.payloadBase64 is not canonical`);
  return {
    engine: asString(requiredField(root, "engine", context), `${context}.engine`),
    caseId: asString(requiredField(root, "caseId", context), `${context}.caseId`),
    kind: kindText,
    width,
    height,
    bytes,
  };
}

function requireOracleKind(value: string, context: string): asserts value is OracleKind {
  if (!VALID_KINDS.has(value)) throw new Error(`${context} has unsupported oracle kind '${value}'`);
}

function parseCli(argv: string[]): CliConfig {
  let caseId = "";
  let kind = "";
  let inputPath = "";
  let outputPath = "";
  let auxCommand = "";
  const references: ReferenceCommand[] = [];
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index];
    const value = argv[index + 1];
    if (value === undefined) throw new Error(`missing value for ${flag}`);
    if (flag === "--case-id") caseId = value;
    else if (flag === "--kind") kind = value;
    else if (flag === "--input") inputPath = value;
    else if (flag === "--output") outputPath = value;
    else if (flag === "--aux") auxCommand = value;
    else if (flag === "--reference") {
      const separator = value.indexOf("=");
      if (separator <= 0 || separator === value.length - 1) {
        throw new Error("--reference must use engine=executable");
      }
      references.push({ engine: value.slice(0, separator), executable: value.slice(separator + 1) });
    } else {
      throw new Error(`unsupported argument '${flag}'`);
    }
    index += 1;
  }
  if (caseId.length === 0 || kind.length === 0 || inputPath.length === 0 || outputPath.length === 0 || auxCommand.length === 0 || references.length === 0) {
    throw new Error("required: --case-id --kind --input --output --aux and at least one --reference engine=executable");
  }
  requireOracleKind(kind, "--kind");
  return { caseId, kind, inputPath, outputPath, auxCommand, references };
}

function runAdapter(executable: string, inputPath: string, context: string): OracleOutput {
  // SAFETY: the buffer encoding overload of spawnSync returns stdout/stderr buffers for this call shape.
  const result = spawnSync(executable, [inputPath], { encoding: "buffer", timeout: 5_000, killSignal: "SIGKILL", maxBuffer: 16 * 1024 * 1024 }) as CommandResult;
  if (result.status !== 0) {
    const stderr = result.stderr.toString("utf8").trim();
    throw new Error(`${context} exited with status ${result.status}: ${stderr}`);
  }
  return parseOracleOutput(result.stdout.toString("utf8"), `${context} stdout`);
}

function comparePixels(aux: OracleOutput, reference: OracleOutput): ComparisonRow {
  if (aux.width !== reference.width || aux.height !== reference.height) {
    return { referenceEngine: reference.engine, agreement: false, maxChannelDelta: 255, mismatchCount: -1, detail: "dimensions differ" };
  }
  if (aux.width === null || aux.height === null || aux.width <= 0 || aux.height <= 0) {
    throw new Error("pixel-rgba8 outputs require positive width and height");
  }
  const expectedLength = aux.width * aux.height * 4;
  if (aux.bytes.length !== expectedLength || reference.bytes.length !== expectedLength) {
    return { referenceEngine: reference.engine, agreement: false, maxChannelDelta: 255, mismatchCount: -1, detail: "RGBA8 byte length differs" };
  }
  let mismatchCount = 0;
  let maxChannelDelta = 0;
  const length = aux.bytes.length;
  for (let index = 0; index < length; index += 1) {
    const delta = Math.abs(aux.bytes[index] - reference.bytes[index]);
    if (delta > 0) mismatchCount += 1;
    if (delta > maxChannelDelta) maxChannelDelta = delta;
  }
  return {
    referenceEngine: reference.engine,
    agreement: maxChannelDelta <= 1,
    maxChannelDelta,
    mismatchCount,
    detail: maxChannelDelta <= 1 ? "within <= 1 LSB per channel" : "exceeds 1 LSB per channel",
  };
}

function compareCanonical(aux: OracleOutput, reference: OracleOutput): ComparisonRow {
  const agreement = aux.bytes.equals(reference.bytes);
  return {
    referenceEngine: reference.engine,
    agreement,
    maxChannelDelta: 0,
    mismatchCount: agreement ? 0 : 1,
    detail: agreement ? "canonical payloads identical" : "canonical payloads differ",
  };
}

function writeReport(config: CliConfig, rows: ComparisonRow[]): void {
  const report = {
    caseId: config.caseId,
    kind: config.kind,
    comparisons: rows.length,
    agreements: rows.filter((row) => row.agreement).length,
    discrepancies: rows.filter((row) => !row.agreement),
  };
  writeFileSync(config.outputPath, `${JSON.stringify(report, null, 2)}\n`);
}

function resolveExecutablePath(command: string): string {
  const token = command.split(/\s+/u)[0] ?? command;
  if (token.length === 0) throw new Error("aux adapter command is empty");
  const candidate = resolve(token);
  if (existsSync(candidate)) return candidate;
  const pathEnv = process.env.PATH ?? "";
  for (const dir of pathEnv.split(delimiter)) {
    if (dir.length === 0) continue;
    const resolved = join(dir, token);
    if (existsSync(resolved)) return resolved;
  }
  throw new Error(`cannot resolve aux adapter binary '${token}' for binarySha256`);
}

function main(): void {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const gitState = probeGit(repoRoot);
  const startedAt = nowRfc3339Utc();
  const config = parseCli(process.argv.slice(2));
  const inputBytes = readFileSync(config.inputPath);
  if (inputBytes.length === 0) throw new Error("oracle input file is empty");
  const aux = runAdapter(config.auxCommand, config.inputPath, "aux adapter");
  validateIdentity(aux, config.caseId, config.kind, "aux adapter", "aux");
  const rows: ComparisonRow[] = [];
  for (const reference of config.references) {
    const outcome = runAdapter(reference.executable, config.inputPath, `reference adapter '${reference.engine}'`);
    validateIdentity(outcome, config.caseId, config.kind, `reference adapter '${reference.engine}'`, reference.engine);
    rows.push(config.kind === "pixel-rgba8" ? comparePixels(aux, outcome) : compareCanonical(aux, outcome));
  }
  const endedAt = nowRfc3339Utc();
  writeReport(config, rows);
  const binaryPath = resolveExecutablePath(config.auxCommand);
  const agreements = rows.filter((row) => row.agreement).length;
  const discrepancies = rows.length - agreements;
  writeReceiptForFile(config.outputPath, {
    gate: `oracle/${config.kind}`,
    repoRoot,
    binaryPath,
    argv: [process.argv[0] ?? "node", ...process.argv.slice(1)],
    startedAt,
    endedAt,
    corpus: makeCorpus("differential-oracle"),
    selection: makeSelection("subset", config.caseId, null),
    counts: makeCounts({ pass: agreements, fail: discrepancies }),
    processModel: "subprocess",
    gitState,
  });
  if (rows.some((row) => !row.agreement)) process.exitCode = 2;
}

function validateIdentity(output: OracleOutput, caseId: string, kind: OracleKind, context: string, engine?: string): void {
  if (engine !== undefined && output.engine !== engine) throw new Error(`${context} returned engine '${output.engine}' instead of '${engine}'`);
  if (output.caseId !== caseId) throw new Error(`${context} returned caseId '${output.caseId}' instead of '${caseId}'`);
  if (output.kind !== kind) throw new Error(`${context} returned kind '${output.kind}' instead of '${kind}'`);
}

try {
  main();
} catch (error) {
  const message = error instanceof Error ? error.message : "differential oracle failed";
  console.error(`run-differential-oracle: ${message}`);
  process.exitCode = 1;
}
