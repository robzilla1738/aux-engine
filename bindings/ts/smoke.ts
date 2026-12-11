/** Smoke test for the TypeScript binding (run with `node smoke.ts`). */
import {
  ABI_VERSION,
  AUX_ENGINE_EVAL_ERROR,
  AUX_ENGINE_OK,
  AUX_ENGINE_TRUNCATED,
  AuxEngine,
  EvalError,
  abiVersion,
  encodeExpression,
  evaluateOrThrow,
  finishEval,
  isEvalStatus,
} from "./aux-engine.ts";

function check(condition: boolean, message: string): void {
  if (!condition) {
    throw new Error(`smoke failed: ${message}`);
  }
}

check(abiVersion() === ABI_VERSION, "abiVersion must equal ABI_VERSION");
check(isEvalStatus(AUX_ENGINE_OK), "OK must be a status");
check(!isEvalStatus(999), "999 must not be a status");

const encoded = encodeExpression("1+2");
const ok = finishEval(AUX_ENGINE_OK, { bytes: encoded, length: encoded.length });
check(ok.status === AUX_ENGINE_OK, "finishEval must pass through OK");
if (ok.status === AUX_ENGINE_OK) {
  check(ok.value === "1+2", "finishEval must decode the expression bytes");
}

const truncated = finishEval(AUX_ENGINE_TRUNCATED, {
  bytes: encoded,
  length: encoded.length,
});
check(truncated.status === AUX_ENGINE_TRUNCATED, "TRUNCATED must stay a failure");

const short = finishEval(AUX_ENGINE_OK, { bytes: encoded, length: encoded.length + 1 });
check(short.status === AUX_ENGINE_TRUNCATED, "overlong length must report TRUNCATED");

const engine = new AuxEngine((expression: string) => {
  if (expression === "nope") {
    return { status: AUX_ENGINE_EVAL_ERROR };
  }
  return { status: AUX_ENGINE_OK, value: "3" };
});
check(engine.evaluateOrThrow("1+2") === "3", "AuxEngine must evaluate through the native binding");
let threw = false;
try {
  engine.evaluateOrThrow("nope");
} catch (error) {
  threw = error instanceof EvalError;
}
check(threw, "a failed outcome must throw an EvalError");
check(evaluateOrThrow({ status: AUX_ENGINE_OK, value: "a" }) === "a", "evaluateOrThrow must pass values");

console.log(`version=${abiVersion().toString()} value=3`);
