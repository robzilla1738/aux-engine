// Typed JSON boundary validation helpers compliant with Aux Engine Oxlint anti-slop rules.

export type JsonObject = { [key: string]: JsonValue };
export type JsonValue = null | boolean | number | string | JsonValue[] | JsonObject;

export function tagOf(value: JsonValue): string {
  return Object.prototype.toString.call(value);
}

export function validateJsonValue(value: JsonValue, context: string): void {
  const tag = tagOf(value);
  if (value === null || tag === "[object Boolean]" || tag === "[object String]") return;
  if (tag === "[object Number]") {
    // SAFETY: the preceding exact number tag check establishes the numeric invariant.
    if (!Number.isFinite(value as number)) {
      throw new Error(`${context} contains a non-finite number`);
    }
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

export function parseJsonValue(text: string, context: string): JsonValue {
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

export function asObject(value: JsonValue, context: string): JsonObject {
  if (tagOf(value) !== "[object Object]") {
    throw new Error(`${context} must be an object`);
  }
  // SAFETY: the preceding exact object tag check establishes the plain-object invariant.
  return value as JsonObject;
}

export function asArray(value: JsonValue, context: string): JsonValue[] {
  if (!Array.isArray(value)) {
    throw new Error(`${context} must be an array`);
  }
  return value;
}

export function asString(value: JsonValue | undefined, context: string): string {
  if (value === undefined || value === null || tagOf(value) !== "[object String]") {
    throw new Error(`${context} must be a string`);
  }
  // SAFETY: the preceding exact string tag check establishes the string invariant.
  return value as string;
}

export function asNumber(value: JsonValue | undefined, context: string): number {
  if (
    value === undefined ||
    value === null ||
    tagOf(value) !== "[object Number]" ||
    !Number.isFinite(value)
  ) {
    throw new Error(`${context} must be a finite number`);
  }
  // SAFETY: the preceding exact number tag and finiteness checks establish the number invariant.
  return value as number;
}

export function asBoolean(value: JsonValue | undefined, context: string): boolean {
  if (value === undefined || value === null || tagOf(value) !== "[object Boolean]") {
    throw new Error(`${context} must be a boolean`);
  }
  // SAFETY: the preceding exact boolean tag check establishes the boolean invariant.
  return value as boolean;
}

export function optionalString(obj: JsonObject, key: string, fallback: string): string {
  const val = obj[key];
  if (val === undefined || val === null) return fallback;
  return asString(val, key);
}

export function optionalNumber(obj: JsonObject, key: string, fallback: number): number {
  const val = obj[key];
  if (val === undefined || val === null) return fallback;
  return asNumber(val, key);
}

export function optionalBoolean(obj: JsonObject, key: string, fallback: boolean): boolean {
  const val = obj[key];
  if (val === undefined || val === null) return fallback;
  return asBoolean(val, key);
}

export function requiredField(obj: JsonObject, key: string, context: string): JsonValue {
  const value = obj[key];
  if (value === undefined) {
    throw new Error(`${context} missing field '${key}'`);
  }
  return value;
}
