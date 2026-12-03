// Shared js-completion oracle prelude. This exact source executes inside every
// engine under comparison (Aux Engine, V8, JavaScriptCore), so engine differences
// in the harness itself are part of the measured differential surface.
// Spec: Aux Engine SPEC §24 (differential oracles).
//
// Type discrimination uses the ECMA-262-pinned Object.prototype.toString tag
// channel rather than typeof: the tag is the domain value every engine must
// produce identically, and branching on it needs no representation probing.
var __oracleEmit = globalThis.print;
globalThis.__oraclePrints = [];
globalThis.print = function print(value) {
  globalThis.__oraclePrints.push(value);
};
function __oracleTagOf(value) {
  return Object.prototype.toString.call(value).slice(8, -1);
}
function __oracleNormalize(value) {
  var tag = __oracleTagOf(value);
  if (tag === "Undefined") return "undefined";
  if (tag === "Null") return "null";
  if (tag === "Number") {
    if (Number.isNaN(value)) return "NaN";
    if (value === Infinity) return "Infinity";
    if (value === -Infinity) return "-Infinity";
    if (Object.is(value, -0)) return "-0";
    return String(value);
  }
  if (tag === "BigInt") return value + "n";
  if (tag === "String") return JSON.stringify(value);
  if (tag === "Boolean") return String(value);
  if (tag === "Symbol") return String(value);
  if (tag === "Function" || tag === "AsyncFunction" || tag === "GeneratorFunction") {
    return "[function " + (value.name || "") + "]";
  }
  if (tag === "Array") return "[array " + value.length + "]";
  return "[object " + tag + "]";
}
