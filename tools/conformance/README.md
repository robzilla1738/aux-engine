# Conformance harness and failure data

Spec: Aux Engine SPEC §1 (WPT/Test262 north-star gates), §24 (conformance
suites and differential oracles). This directory owns reproducible full-suite
harnesses and honest receipts. It does **not** edit `wpt-exclusions.toml`, test
tolerances, timeouts or engine budgets, and never turns an unrun/unsupported
item into a pass.

## Whole-corpus WPT inventory and harness

Files:

- `wpt_inventory.py` — discovers every top-level WPT directory and every WPT
  manifest test item, including `.any.js` variants, worker/serviceworker/module
  variants, query/fragment variants and HTTPS variants. Uses the pinned WPT
  checkout's own `tools/manifest/sourcefile.py` when present (`wpt-manifest`);
  a built-in classifier with the same naming/markup rules covers synthetic
  fixtures and is cross-checked against the official parser by the unit tests.
- `wpt_harness.py` — plans and executes every item honestly. Supported shapes
  run through the available Aux runners; everything else is recorded as an
  explicit `unmeasured` result with a reason and stays in the denominator.
- `crashtest_runner.py` — `ae-shell-headless` crash/no-crash adapter with the
  fixed WPT 10-second crashtest timeout. Crash signals, timeouts, exit failures
  and missing output are failures, never passes.

Denominator definition (`aux-engine/conformance/wpt-denominator/1`):

- All manifest test items (`testharness`, `reftest`, `crashtest`,
  `print-reftest`, `manual`, `wdspec`, `aamtest`, `conformancechecker`,
  `visual`, `test262`) across every standard top-level WPT directory. Support
  files and spec-link metadata are not test items.
- Excluded top-level directories from `wpt-exclusions.toml` are reported in
  `exclusions` and removed from the included denominator only; the whole-corpus
  count still includes them. In the pinned checkout the four audited excluded
  directories are absent (`excluded_items: 0`), so whole and included totals
  currently agree.
- On the pinned corpus the denominator is 134,275 manifest test items across
  272 standard top-level directories (282 all top-level directories; 10
  non-test directories).

Status policy (`aux-engine/conformance/wpt-full-suite/1`):

| status | meaning |
| --- | --- |
| `pass` | supplied runner completed the selected item and its subtests/reference matched |
| `fail` | runner measured a test failure, unsupported subtest requirement, skipped include, mismatch or crash/exit failure |
| `error` | harness/runner could not execute or report the item |
| `unmeasured` | item was not run; `reason` names the missing dependency, unsupported variant, manual test, or `not-selected` in a partial run |
| `excluded` | top-level directory listed in `wpt-exclusions.toml` |

Only `pass` counts as passed; `unmeasured` is counted in the denominator and
reported separately so a partial run cannot look complete. `selection.mode ==
"filtered"` and `is_full_corpus == false` mark subset/smoke runs.

Commands from the repository root:

```sh
# Discovery / denominator only (whole corpus, no execution)
python3 -B tools/conformance/wpt_inventory.py \
  --corpus-root .corpora/wpt --exclusions wpt-exclusions.toml \
  --out evidence/moonshot05/conformance/wpt-denominator.json --jobs 8

# Dependency probe (runners, wptserve, browsers, wptrunner, testdriver)
python3 -B tools/conformance/wpt_harness.py --probe-only \
  --corpus-root .corpora/wpt --runner-dir target/debug \
  --out evidence/moonshot05/conformance/wpt-dependencies.json

# Full-suite run (all items; build the aux runners first so target/debug has them)
python3 -B tools/conformance/wpt_harness.py \
  --corpus-root .corpora/wpt --exclusions wpt-exclusions.toml \
  --runner-dir target/debug --out target/conformance/wpt-full.json

# Selected smoke run (keeps the whole denominator and marks the rest unmeasured)
python3 -B tools/conformance/wpt_harness.py \
  --corpus-root .corpora/wpt --exclusions wpt-exclusions.toml \
  --runner-dir target/debug --inventory-jobs 8 \
  --select-source dom/events/AddEventListenerOptions-once.any.js \
  --select-source css/css-color/a98rgb-001.html \
  --select-source url/idlharness.any.js \
  --select-source dom/crashtests/adoptNode-reparenting.html \
  --select-source wasm/jsapi/module/constructor.any.js \
  --out evidence/moonshot05/conformance/wpt-smoke-selected-receipt.json
```

Supported runner routing:

- `wpt_dom_runner`: `.html` testharness items and window `.any.js` items.
- `wpt_idlharness_runner`: window `.idlharness.*.js` / `idlharness.*.js`
  sources.
- `wpt_wasm_runner`: window `wasm/jsapi/**/*.any.js` items (staged one source
  file per invocation because the runner accepts a directory root).
- `wpt_reftest_runner`: reftests with the default 800x600 viewport, 1x DPR,
  no testdriver and no server substitution.
- `crashtest_runner.py`: local `.html`/`.htm` crashtests through
  `ae-shell-headless render`.
- Everything else is `unmeasured` with an explicit reason: worker/shared/
  service/module variants, jsshell, HTTPS/server substitution, `.window.js`
  non-idlharness, print-reftest, wdspec/WebDriver, aamtest, conformance
  checker, visual browser tests, WPT vendored Test262 wrapper, manual tests,
  reftest non-default viewport/DPR/testdriver.

Real `wptserve` HTTP (`tools/wptserve`) and its `testdriver.js` HTTP resources
are probed by `wpt_harness.py`; the vendored server currently starts and
serves `/common/blank.html` with HTTP 200 on this host. The Aux in-process
runners load from disk (no HTTP transport), so HTTPS/`.sub` tests remain
explicitly unmeasured. The DOM prelude provides a limited in-process
`test_driver` subset (`click`, `get_computed_label`, `get_computed_role`);
full browser `testdriver` and all browser/wptrunner/WDSpec/Safari/Firefox/Chrome
oracles are reported as missing dependencies unless present.

Measured smoke receipt (`evidence/moonshot05/conformance/wpt-smoke-selected-receipt.json`):
whole denominator 134,275; selected 9 items (5 source files); 5 pass
(DOM 4/4 subtests, IDL harness 77/77, WASM 10/10, reftest pixel-identical,
crashtest no-crash), 4 unmeasured (worker/jsshell variant dependencies), the
remaining 134,266 unmeasured `not-selected`. Dependency probe
(`wpt-dependencies.json`) records 30 missing dependencies including Chrome
WebDriver/wptrunner for all three browsers, full browser testdriver, worker
runtimes, HTTPS transport, print-reftest, aamtest, conformance checker, visual
and WPT Test262 wrapper.

## Full Test262 all-four-tiers orchestrator

`test262_all_tiers.py` enumerates every non-staging `.js` test below
`.corpora/test262/test` excluding `*_FIXTURE.js` (same selection as the Rust
runner's `load_selected_test262_cases`), splits the sorted list into
deterministic chunks (default 512), stages chunks by hard-link/copy, runs the
pinned `test262_runner` with `--tier all`, validates each shard, merges into one
deterministic parity-matrix JSON, and keeps per-chunk checkpoints for resume.

There are deliberately **no** sampling/filter/skip/exclude/tier/timeout flags.
`--state-dir` stores `config.json`, `reports/chunk-NNNN.json`; compatible runs
resume automatically, `--resume` requires an existing checkpoint, and
`--fresh` discards only a compatible managed state directory. A changed
corpus/harness/runner/chunk layout is rejected unless `--fresh` is passed.
Every merged report is validated against the enumerated denominator and all
four tier summaries.

```sh
# Subset smoke run (38 cases) used for this wave's measured receipt
python3 -B tools/conformance/test262_all_tiers.py \
  --tests-root .corpora/test262/test/language/statements/while \
  --harness .corpora/test262/harness --runner target/debug/test262_runner \
  --out evidence/moonshot05/conformance/test262-while-all-tiers-smoke.json \
  --state-dir target/conformance/test262-while-state \
  --meta-out evidence/moonshot05/conformance/test262-while-all-tiers-smoke.meta.json \
  --chunk-size 20 --jobs 4

# Full-corpus run (52,336 cases on the pinned Test262 corpus). This is long;
# resume with the same --state-dir after interruption.
python3 -B tools/conformance/test262_all_tiers.py \
  --harness .corpora/test262/harness --runner target/debug/test262_runner \
  --out target/conformance/test262-full-all-tiers.json \
  --state-dir target/conformance/test262-full-state --chunk-size 512 --jobs 4
```

Measured subset smoke (`test262-while-all-tiers-smoke.json`, `is_full_corpus:
false`): 38 cases in 21.1s wall with chunk size 20 and jobs 4; Tier 0 38/38,
Tier 1 0/38 (`22` deoptimized, `16` unavailable), Tier 2 22/38 emitted,
Tier 3 1/38 emitted. The full 52,336-case all-four-tiers run was **not** run
in this workspace; linear extrapolation of the measured 38-case cost gives
about 8 hours of wall time (21.1s × 52,336/38), and the existing Moonshot 04
record notes ~4.3s for heavy regex cases, so worst-case wall time is longer.
No full-run claim is made here.

## 100-site compatibility lab

`run_100_site_lab.py` wraps the existing `tools/compat/live-lab.ts` 100-site
corpus with preflight checks (pinned Chrome version + launch, network DNS/TCP
to corpus hosts, `ae-shell-headless` local fixture smoke, Node, live-lab
script) and writes a deterministic receipt. Blockers are explicit; a blocked
host never runs the lab or emits metrics.

```sh
python3 -B tools/conformance/run_100_site_lab.py \
  --repo-root . --label moonshot05-conformance-preflight \
  --out-receipt evidence/moonshot05/conformance/100-site-lab-preflight.json \
  --preflight-only

# On a host that passes all preflight checks (run from repository root with
# `.corpora` provisioned and target/debug/ae-shell-headless built):
python3 -B tools/conformance/run_100_site_lab.py \
  --repo-root . --label moonshot05-conformance-100 \
  --out-receipt evidence/moonshot05/conformance/100-site-lab-receipt.json
```

The last run is recorded in
[`100-site-lab-final-receipt.json`](../../evidence/moonshot05/conformance/100-site-lab-final-receipt.json)
and [`100-site-lab-final.json`](../../evidence/moonshot05/conformance/100-site-lab-final.json)
(engine `e25d6b224`, December 21, 2026): 72/100 meaningful and 63/100
recognizably-correct desktop pages, 15/20 priority recognizable, 10 timeouts
and no crashes.

An earlier attempt on a macOS host (`100-site-lab-preflight.json`) was **blocked**
(exit 2). Blockers: `chrome-launch-failed` (Chrome for Testing 160.0.8195.7
verifies by version but aborts with exit `-6`/`SIGABRT` before producing a
screenshot) and `network-unreachable` (corpus hosts do not resolve). The
comparison baseline is `evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json`
at engine `63f3e5bc8`, 68/100 recognizably-correct desktop, 13/20 priority
recognizable.

## Failure-ranking input for the scoreboard lane

`failure_ranking.py` reads existing measured receipts (100-site root-cause
clusters, latest WPT DOM suite receipts preferring full over toplevel,
Wave-4 DOM/HTML IDL harness receipts, all HTML reflection receipts, reftest
ratchets and the recorded full Tier-2 Test262 receipt), verifies each input's
SHA-256, and writes deterministic rows with `tests_blocked`/`tests_failing`/
`tests_unsupported` and `sites_blocked`/`priority_sites_blocked`. Primary rank
sorts by `sites_blocked`, then `tests_blocked`, then id; `rank_by_tests` and
`rank_by_sites` provide independent orders for the scoreboard.

```sh
python3 -B tools/conformance/failure_ranking.py --repo-root . \
  --out evidence/moonshot05/conformance/failure-ranking.json
```

Measured input has 33 rows from 29 receipts (`failure-ranking.json`). Top
site blockers: `svg-unsupported-elements` (13 sites, 5 priority),
`bot-challenge-or-auth-wall` (10 sites, 1 priority),
`js-runtime-errors-degraded` (9 sites), `layout-visual-divergence` (6 sites).
Top test blockers include WPT DOM ranges (5,882 blocked subtests in the full
receipt), HTML reflection suites and Test262 Tier-2 full-corpus failures
(9,737 blocked cases). The site rows still come from the December 17 lab
report, because `failure_ranking.py` prefers that file (`DEFAULT_COMPAT_LAB`)
over the final Moonshot 05 one.

## Tests

```sh
python3 -B -m unittest discover -s tools/conformance -p 'test_*.py' -v
```

The suite covers discovery/denominator, variant expansion, exclusion manifest
parsing (without modifying `wpt-exclusions.toml`), honest unmeasured/missing
dependency reporting, runner mapping and receipt determinism with fake
runners, cross-checking the built-in classifier against the pinned WPT
manifest parser, crashtest pass/crash/timeout/missing handling, Test262
checkpoint/resume and four-tier validation, 100-site preflight success/blocked
paths, and failure-ranking determinism.
