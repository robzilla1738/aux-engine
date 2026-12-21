# Lane S — real page-script JIT tiers and native-time reporting

Base: `333f0168f` (`m05/jit`), measured on macOS arm64 (`darwin 27.3.0`,
Apple M1 Pro), rustc `1.99.0` release build of `ae-shell-headless`.

## What is wired

- `ae-jit::ScriptTier` (`tier0-interpreter`, `tier1-baseline-jit`,
  `tier2-fast-optimizing-jit`, `tier3-peak-optimizing-compiler`) is the shared
  forced-tier policy. Tier 0 remains the default and the interpreter reference.
- `configure_script_tier` installs the persistent loop compiler:
  - Tier 0: no compiler (`clear_loop_compiler`).
  - Tier 1 and Tier 2: `NumericLoopCompiler` for loop OSR.
  - Tier 3: `PeakLoopCompiler` for peak-optimized loop OSR.
  - Hosts without strict W^X publication stay on Tier 0 with no compiler.
- `ae_jit::eval_script` plans and installs real guarded regions for each
  classic page script:
  - Tier 1: `tier1` entry region plus `tier1_returns` helper baseline return
    templates.
  - Tier 2: `tier2_regions` guarded regions.
  - Tier 3: `tier3_regions` peak regions.
  - A source/function outside the subset falls back to ordinary `Realm::eval`
    and stays interpreted.
- The policy is wired into `ae-runtime::WindowProxy` (`script_tier` /
  `set_script_tier`, used by the headless render path), `ae-devtools::Session`
  and `ae-embed::Embed` (`script_tier` / `set_script_tier`, used by the
  embedder/headed shell), `ae-shell-headless::RenderOptions::script_tier`, and
  the CLI `ae-shell-headless render ... --js-tier <0..3|label>`.
- `ae-js-vm` records only measured execution of published native leaves:
  loop-body `CompiledLoop::run` when `Engine::Machine`, and
  `Tier1Executor::execute` when the executor reports `Engine::Machine`.
  Hand-written/test executors default to `Engine::Emulated` and are not
  counted. W^X publication moved to region installation outside the timed
  execution window; OSR compile time is measured separately and excluded from
  interpreted time. Hosts without W^X report zero native time.
- `ae-base::phase_trace` always emits `script_tier`, `script_native_pct`,
  `script_native_ns`, `script_interp_ns`, `script_native_calls`,
  `script_native_loop_calls`, `script_native_region_calls`, and
  `script_interpreted_steps` in the phase-trace JSON and in the headless
  `--report` root (`--report` also embeds the full `phase_trace`).

Honest interpretation: `script_native_ns` is wall-clock time around the native
leaf invocation (including the clock-read overhead), never compilation or
publication. `script_interp_ns` is script-epoch wall time outside native leaves
and OSR compilation; it includes Tier 0 dispatch, guards, host calls made from
interpreted code, and internal page bridge scripts.

## Deterministic fixture and release measurements

The committed fixture is `TIER_FIXTURE` in
`crates/ae-shell-headless/tests/page_script_tiers.rs`: a hot numeric
`while` loop (`sum(1200)`), a helper `addOne` called 120 times inside a
call-containing loop, and a string argument that deopts the helper guard and
resumes in Tier 0. All four tiers render byte-identical PNGs.

Command per tier (`t` = 0..3), repeated 5 times per tier; numbers are medians:

```sh
cargo build --release -p ae-shell-headless
./target/release/ae-shell-headless render fixture.html out.png \
  --trace trace.json --js-tier "$t"
```

| Tier | `script_native_pct` (5-run median; range) | `script_native_ns` | `script_interp_ns` | `script_native_calls` (loop / region) | `script_interpreted_steps` |
| --- | --- | ---: | ---: | --- | ---: |
| Tier 0 interpreter | 0.00% (0.00–0.00) | 0 | 2,031,293 | 0 (0 / 0) | 23,534 |
| Tier 1 baseline JIT | 3.24% (3.09–3.55) | 56,365 | 1,630,343 | 1,316 (1,192 / 124) | 9,814 |
| Tier 2 fast optimizing JIT | 4.61% (4.24–4.70) | 85,533 | 1,793,718 | 2,910 (1,192 / 1,718) | 7,849 |
| Tier 3 peak compiler | 2.95% (2.78–3.05) | 53,079 | 1,753,920 | 1,316 (1,192 / 124) | 11,250 |

Refused-loop boundary fixture (`REFUSED_LOOP_FIXTURE`: a `Math.max` call inside
the loop body), same 5-run release protocol:

| Tier | `script_native_pct` median | `script_native_calls` (loop / region) |
| --- | ---: | --- |
| Tier 0 interpreter | 0.00% | 0 (0 / 0) |
| Tier 1 baseline JIT | 0.21% | 54 (0 / 54) |
| Tier 2 fast optimizing JIT | 0.73% | 220 (0 / 220) |
| Tier 3 peak compiler | 0.02% | 4 (0 / 4) |

`script_native_loop_calls == 0` in every tier for the refused loop: the call
in the body is outside the numeric loop subset and is never claimed as native
OSR; the nonzero region counts are adjacent eligible comparison/arithmetic
leaves, and all tiers produce identical PNGs.

## Guarding tests

- `cargo test -p ae-base phase_trace`: schema/zero-field emission and
  script-sample serialization (`script_native_pct:27.27`, counters, tier label).
- `cargo test -p ae-js-vm --lib`: 504 passed (telemetry hooks only active under
  a phase-trace session; Test262/unit timing unaffected).
- `cargo test -p ae-jit`: unit + all integration suites passed, including
  `script_tier::tests::tier_labels_and_parse_round_trip`.
- `cargo test -p ae-runtime --lib forced_page_script_tiers`: all four forced
  tiers agree on the deterministic document including guard deopt fallback;
  138 runtime lib tests passed.
- `cargo test -p ae-embed --lib forced_script_tiers`: all four tiers agree
  through `Embed::eval_js`, Tier 0 has zero native calls, higher tiers reach
  native loop OSR when the host supports W^X; all 40 embed lib tests passed.
- `cargo test -p ae-shell-headless --test page_script_tiers --test phase_trace
  --test dynamic_scripts`: 3 + 3 + 3 passed. The page-tier test asserts
  identical PNG bytes, positive native loop/region counts for Tiers 1–3 (gated
  on `host_can_publish_native` with an explicit zero-native boundary on
  unsupported hosts), zero native for Tier 0, refused-loop honesty, all trace
  fields, and CLI `--js-tier 2` trace/report fields.
- `cargo test -p ae-testing --test replay_render`: passed.
- Clippy `-D warnings` on `ae-base`, `ae-js-vm`, `ae-jit`, `ae-runtime`,
  `ae-devtools`, `ae-embed`, `ae-shell-headless` `--all-targets`: clean.

## Remaining honest gaps

- Full-function machine-code lowering is not implemented in `ae-js-vm`; page
  scripts reach native code only through the guarded region subset and pure
  numeric loop OSR. Calls, property/array accesses outside guarded shapes,
  control flow/refused operators, `with`, accessors, and similar shapes stay
  interpreted and deopt with typed reasons.
- Guarded regions are planned only for classic script evaluations.
  `<script type="module">` evaluation gets the persistent loop compiler (so
  eligible loops OSR) but no per-module guarded-region planning; timer,
  animation-frame, and event-listener callbacks likewise get persistent loop
  OSR but no per-callback region planning.
- The whole-entry baseline `emit` path is not used on live pages because it
  bypasses realm globals and DOM state; web pages use realm-integrated guarded
  regions instead.
- Native percentages above are small because the deterministic fixture spends
  most script time in Tier 0 loop headers/guards, DOM bridge work, and the
  page's internal script-stack bridge evaluations; the measured native leaf
  work is bounded by the chosen 1,200-iteration loop and short helper bodies.
- Test262 exclusions, tolerances, timeouts, and sampling were not changed.
