/** Typed description of the `libaux_engine` C ABI. Version 1. */

export const ABI_VERSION = 1;

export const AUX_ENGINE_OK = 0;
export const AUX_ENGINE_NULL_POINTER = 1;
export const AUX_ENGINE_INVALID_UTF8 = 2;
export const AUX_ENGINE_TRUNCATED = 3;
export const AUX_ENGINE_EVAL_ERROR = 4;
export const AUX_ENGINE_INVALID_LENGTH = 5;

export const ABI_VERSION_SYMBOL = "aux_engine_abi_version";
export const EVAL_SYMBOL = "aux_engine_eval";

export type EvalStatus =
  | typeof AUX_ENGINE_OK
  | typeof AUX_ENGINE_NULL_POINTER
  | typeof AUX_ENGINE_INVALID_UTF8
  | typeof AUX_ENGINE_TRUNCATED
  | typeof AUX_ENGINE_EVAL_ERROR
  | typeof AUX_ENGINE_INVALID_LENGTH;

export type EvalBytes = {
  readonly bytes: Uint8Array;
  readonly length: number;
};

export type EvalSuccess = {
  readonly status: typeof AUX_ENGINE_OK;
  readonly value: string;
};

export type EvalFailure = {
  readonly status: Exclude<EvalStatus, typeof AUX_ENGINE_OK>;
};

export type EvalOutcome = EvalSuccess | EvalFailure;

export type AbiVersionBinding = {
  readonly symbol: typeof ABI_VERSION_SYMBOL;
  readonly returns: "u32";
};

export type EvalBinding = {
  readonly symbol: typeof EVAL_SYMBOL;
  readonly expression: "utf8-pointer-length";
  readonly output: "caller-buffer";
  readonly outLength: "usize-out";
  readonly returns: "i32";
};

const STATUS_CODES: readonly EvalStatus[] = [
  AUX_ENGINE_OK,
  AUX_ENGINE_NULL_POINTER,
  AUX_ENGINE_INVALID_UTF8,
  AUX_ENGINE_TRUNCATED,
  AUX_ENGINE_EVAL_ERROR,
  AUX_ENGINE_INVALID_LENGTH,
];

export function abiVersion(): number {
  return ABI_VERSION;
}

export function abiVersionBinding(): AbiVersionBinding {
  return { symbol: ABI_VERSION_SYMBOL, returns: "u32" };
}

export function evalBinding(): EvalBinding {
  return {
    symbol: EVAL_SYMBOL,
    expression: "utf8-pointer-length",
    output: "caller-buffer",
    outLength: "usize-out",
    returns: "i32",
  };
}

export function isEvalStatus(code: number): code is EvalStatus {
  for (const status of STATUS_CODES) {
    if (status === code) return true;
  }
  return false;
}

export function encodeExpression(expression: string): Uint8Array {
  return new TextEncoder().encode(expression);
}

function failure(status: Exclude<EvalStatus, typeof AUX_ENGINE_OK>): EvalFailure {
  return { status };
}

export function finishEval(status: EvalStatus, output: EvalBytes): EvalOutcome {
  if (status !== AUX_ENGINE_OK) {
    return failure(status);
  }
  if (output.length > output.bytes.length) {
    return failure(AUX_ENGINE_TRUNCATED);
  }
  const view = output.bytes.subarray(0, output.length);
  try {
    return { status: AUX_ENGINE_OK, value: new TextDecoder("utf-8", { fatal: true }).decode(view) };
  } catch {
    return failure(AUX_ENGINE_INVALID_UTF8);
  }
}
