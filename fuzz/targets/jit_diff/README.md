# `jit_diff` — Tier 1 codegen differential fuzzer

Compares the Tier 0 interpreter against the Tier 1 baseline JIT over random
numeric and bitwise expression ASTs. Spec: `SPEC.md` §14 (four-tier pipeline)
and §24 (differential oracles and fuzzing).

```fish
cd fuzz
cargo run --offline --bin jit_diff -- --cases 10000
```

The binary exits non-zero on any divergence or harness error. Options:

| Flag | Default | Meaning |
| --- | --- | --- |
| `--seed N` | `0x2026120900000001` | Master seed. Decimal or `0x` hex. |
| `--cases N` | `10000` | Cases to run. |
| `--start N` | `0` | First case index. Reproduces one case with `--cases 1`. |
| `--max-report N` | `8` | Divergences printed with a minimized source. |

Each case derives its own SplitMix64 stream from `(seed, index)`, so a case is
reproducible independently of `--start` and of how many cases ran before it.
The runner prints the replay command for every reported divergence.

## Protocol

1. **Generate** a random expression AST from numeric literals and
   `+ - * / % << >> >>> & | ^`, with unary `- + ~`. The root is always a binary
   operation because the baseline only publishes a computed entry node.
   Literals cover small integers, fractions, subnormals, `f64::MAX`, and the
   `2^31`, `2^32`, `2^53`, and `2^63` boundaries. A small "special" pool forces
   `NaN`, `±Infinity`, `+0`, and `-0` into trees where the random literals would
   rarely reach them.
2. **Tier 0** evaluates the rendered source in `ae_js_vm::Realm`. The completion
   text is parsed back to an exact `f64`; a zero completion is probed once with
   `1/value < 0` because JavaScript's number display folds `-0` to `"0"`.
3. **Tier 1** evaluates the same source through `ae_jit::emit`, which publishes
   a leaf exactly when `ae_jit::eval` would report `Outcome::Emitted`. The
   returned `x0` is an exact `i64` for an exact-integer result and IEEE-754 bits
   otherwise; the oracle is encoded with the same rule, so the comparison is on
   raw bits. Two NaNs compare equal (payloads are not observable in
   ECMAScript), and payload differences are counted separately.

A `Baseline::Deopt` has no Tier 1 value and is counted as a deopt, never as a
pass. A leaf that fails to parse or publish is a harness error and fails the
run.

## Invariant

Zero divergences over 10,000 cases. Deopts are reported, not suppressed:
a run with a low emission rate is visible in the summary and is not a pass.

The first run of this target found a remainder divergence; see the lane report.
`ae-codegen`'s `FRem` lowering computes `n - d * trunc(n/d)` in floating point
instead of the exact IEEE remainder, so `1e308 % 3` returned `0` in Tier 1 while
Tier 0 returns `2`. `%` is now exact or a counted deopt: `ae-codegen` proves each
`frem` operand pair against IEEE `%` before publishing, so an inexact pair shows
up in `deopt=`, never in `divergences=`.
