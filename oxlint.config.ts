import { defineConfig } from "oxlint";

export default defineConfig({
  ignorePatterns: [
    "target/**",
    "out/**",
    "node_modules/**",
    ".agent/**",
    ".agents/**",
    ".claude/**",
    ".codex/**",
    ".continue/**",
    ".cursor/**",
    ".gemini/**",
    ".opencode/**",
    ".pi/**",
    ".roo/**",
    ".windsurf/**",
    "tools/oxlint/anti-slop/**",
    "fuzz/seeds/**",
    "tools/perf/js-micro/*.js",
  ],
  jsPlugins: [
    { name: "anti-slop", specifier: "./tools/oxlint/anti-slop/index.ts" },
  ],
  categories: {
    correctness: "error",
    suspicious: "error",
    perf: "error",
  },
  rules: {
    // The oracle prelude executes inside foreign JS engines, where its global
    // channel names are the cross-engine protocol surface; the underscore
    // convention shields them from user-program identifier collisions.
    "no-underscore-dangle": [
      "error",
      {
        allow: [
          "__oraclePrints",
          "__oracleEmit",
          "__oracleNormalize",
          "__oracleTagOf",
          "__oracleError",
          "__oracleOutcome",
          "__oracleErrorClass",
          "__wpt",
          "__wpt_status",
          "__wptFrame",
          "__wptNavigated",
          "__aeSetPointer",
        ],
      },
    ],
    "anti-slop/no-chained-type-assertions": "error",
    "anti-slop/no-conditional-empty-object-spread": "error",
    "anti-slop/no-known-value-widening": "error",
    "anti-slop/no-module-mocking": "error",
    "anti-slop/no-object-parameters": "error",
    "anti-slop/no-reflect-apply": "error",
    "anti-slop/no-reflect-get": "error",
    "anti-slop/no-runtime-typeof": "error",
    "anti-slop/no-shape-in-symbol-names": "error",
    "anti-slop/no-unknown-parameters": "error",
    "anti-slop/no-unknown-returns": "error",
    "anti-slop/no-unknown-type-aliases": "error",
    "anti-slop/no-unsafe-dictionary-type": "error",
    "anti-slop/no-widen-then-assert": "error",
    "anti-slop/require-safety-comment-for-type-assertion": "error",
  },
});
