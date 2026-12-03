// Real reference-oracle adapter for JavaScript shell binaries (js-completion kind).
//
// Spec: Aux Engine SPEC §24 (differential oracles). Executes the input spec's
// `source` program in a genuine shipping-engine shell (V8 via node, or
// JavaScriptCore via the system jsc binary), captures the normalized print
// channel and completion outcome, and emits the oracle output protocol.
// Error message text is never compared across engines: only the spec-defined
// error constructor name, which ECMA-262 pins, enters the payload.

import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync, unlinkSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

interface InputSpec {
  caseId: string;
  kind: string;
  source: string;
}

function isString(value: unknown): value is string {
  return Object.prototype.toString.call(value) === "[object String]";
}

// Type-sound object narrowing: reading a property that a plain object lacks
// yields undefined, which the unknown field type already admits.
function isFieldObject(
  value: unknown,
): value is { caseId: unknown; kind: unknown; source: unknown } {
  return Object.prototype.toString.call(value) === "[object Object]";
}

// I/O boundary validation: the oracle spec arrives as untrusted JSON and is
// narrowed to the domain contract exactly once, here.
function parseInputSpec(raw: string): InputSpec {
  const parsed: unknown = JSON.parse(raw);
  if (!isFieldObject(parsed)) {
    throw new Error("oracle input spec is not an object");
  }
  const { caseId, kind, source } = parsed;
  if (!(isString(caseId) && isString(kind) && isString(source))) {
    throw new Error("oracle input spec requires string caseId, kind, and source");
  }
  return { caseId, kind, source };
}

function main(): void {
  const specPath = process.argv[2];
  const engine = process.argv[3];
  if (!specPath || !engine) {
    throw new Error("usage: oracle-js-shell <spec.json> <v8|javascriptcore>");
  }
  const spec = parseInputSpec(readFileSync(specPath, "utf8"));
  if (spec.kind !== "js-completion") {
    throw new Error(`oracle-js-shell only serves js-completion, not '${spec.kind}'`);
  }

  // The shared prelude is the single source of truth for the cross-engine
  // normalization channel: every engine under comparison executes the exact
  // same source so harness differences cannot masquerade as engine divergence.
  const preludePath = join(dirname(fileURLToPath(import.meta.url)), "oracle-js-prelude.js");
  const prelude = readFileSync(preludePath, "utf8");

  // node ships console.log; the system jsc shell ships only its native
  // print(), captured as __oracleEmit before the shim shadows it.
  const emitChannel = engine === "v8" ? "console.log" : "__oracleEmit";
  const epilogue = `
;${emitChannel}("__ORACLE_RESULT__" + JSON.stringify({
  prints: globalThis.__oraclePrints.map(__oracleNormalize),
  outcome: "normal",
  errorClass: ""
}));
`;
  const catchBlock = `} catch (__oracleError) {
  ${emitChannel}("__ORACLE_RESULT__" + JSON.stringify({
    prints: globalThis.__oraclePrints.map(__oracleNormalize),
    outcome: "throw",
    errorClass: __oracleError && __oracleError.constructor ? __oracleError.constructor.name : "non-error-throw"
  }));
}
`;
  const wrappedSource = `${prelude}\ntry {\n${spec.source}\n${epilogue}\n${catchBlock}`;

  const tempPath = `/tmp/oracle-js-${process.pid}.js`;
  writeFileSync(tempPath, wrappedSource);
  try {
    const executable = engine === "v8"
      ? "node"
      : "/System/Library/Frameworks/JavaScriptCore.framework/Versions/Current/Helpers/jsc";
    const result = spawnSync(executable, [tempPath], {
      encoding: "utf8",
      timeout: 10_000,
      maxBuffer: 4 * 1024 * 1024,
    });
    const stdout = (result.stdout ?? "").toString();
    const marker = stdout.indexOf("__ORACLE_RESULT__");
    let payload: string;
    if (marker >= 0) {
      payload = stdout.slice(marker + "__ORACLE_RESULT__".length).split("\n")[0].trim();
    } else {
      // The shell itself rejected or crashed before the harness could observe:
      // report an engine-error outcome rather than pretending success.
      const stderrFirst = (result.stderr ?? "").toString().split("\n")[0] || "no output";
      payload = JSON.stringify({
        prints: [],
        outcome: "engine-error",
        errorClass: stderrFirst.slice(0, 120),
      });
    }
    const output = {
      engine,
      caseId: spec.caseId,
      kind: spec.kind,
      width: null,
      height: null,
      payloadBase64: Buffer.from(payload, "utf8").toString("base64"),
    };
    process.stdout.write(`${JSON.stringify(output)}\n`);
  } finally {
    try {
      unlinkSync(tempPath);
    } catch {
      // A missing temp file at cleanup is not an oracle failure.
    }
  }
}

main();
