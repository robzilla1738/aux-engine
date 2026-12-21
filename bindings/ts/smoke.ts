/** Smoke test for the TypeScript binding (run with `node smoke.ts`). */
import {
  ABI_VERSION,
  AUX_ENGINE_EVAL_ERROR,
  AUX_ENGINE_OK,
  AUX_ENGINE_TRUNCATED,
  CONTRACT_VERSION,
  HOST_ROUNDTRIP_SYMBOL,
  AuxEngine,
  EvalError,
  abiVersion,
  contractVersion,
  contractVersionBinding,
  encodeExpression,
  evaluateOrThrow,
  finishEval,
  hostRoundtripBinding,
  isEvalStatus,
} from "./aux-engine.ts";

function check(condition: boolean, message: string): void {
  if (!condition) {
    throw new Error(`smoke failed: ${message}`);
  }
}

check(abiVersion() === ABI_VERSION, "abiVersion must equal ABI_VERSION");
check(contractVersion() === CONTRACT_VERSION, "contractVersion must equal CONTRACT_VERSION");
check(contractVersionBinding().symbol === "aux_engine_contract_version", "contract symbol");
check(hostRoundtripBinding().symbol === HOST_ROUNDTRIP_SYMBOL, "host roundtrip symbol");
check(HOST_ROUNDTRIP_SYMBOL === "aux_engine_host_roundtrip", "host roundtrip C symbol");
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
