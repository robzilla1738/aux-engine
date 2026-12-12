# Evidence Bundle Generator

`tools/evidence/bundle.py` collects the conformance evidence JSONs the test
runners emit (Wasm `wast`, `html5lib-tests`, WPT DOM report and WPT ratchet,
Test262 parity matrix and full summary, and WPT pixel comparisons) into one deterministic roadmap bundle:
normalized `passed`/`total` counts per suite, provenance (`sha256` + size for
every input), and the commit the measurement belongs to.

Spec: [SPEC.md §24](../SPEC.md#24-testing-differential-oracles-and-fuzzing)
requires the conformance suites to run continuously and to publish their state.
[ROADMAP-EXECUTION-GRAPH.md §1](./ROADMAP-EXECUTION-GRAPH.md#integrated-implementation-evidence-2026-12-02)
records those measurements as prose; this bundle is the machine-readable form
that a milestone review can hash and diff.

## Check the local baselines

The [current status](STATUS.md) combines four WPT reftest directories
and nine Test262 directories. The CSS Shadow host subset overlaps the
full directory, so it stays out of this bundle. With Python 3.10 or newer
and fish, run the following from the checkout root.

```fish
set inputs
for report in evidence/reftests/*.json evidence/test262-*-all.json
    set suite (basename "$report" .json)
    set -a inputs --input "$suite=$report"
end
python3 -B tools/evidence/bundle.py $inputs --out target/engine-bundle.json
python3 -B tools/evidence/bundle.py $inputs --check target/engine-bundle.json
```

The check verifies the bundle against its inputs. It does not rerun the
engine. For uncommitted changes, the recorded Git hash identifies the
base commit. The input digests identify the measured results.

## Usage

Run the relevant suites first. The example uses generated reports that a
fresh checkout does not include. From the repository root, pass the paths
to the reports you have. The tool resolves `--input` paths from that root.

```sh
python3 tools/evidence/bundle.py \
    --input wast=evidence/wast-final.summary.json \
    --input html5lib-tree=evidence/html5lib-tree.json \
    --input wpt-dom=evidence/wpt-dom.json \
    --input wpt-ratchet=evidence/wpt-ratchet.json \
    --input test262=evidence/aux-test262-full.json \
    --out evidence/roadmap-bundle.json
```

Each input contributes its own measurement. Any subset is valid. Add one
`--input` for each reftest report you want in the bundle. The default sidecar
`<out>.manifest.json` records digests for the bundle, inputs, and referenced
artifacts. Use `--bundle-dir DIR` to package a copy of each available file.

`--commit` overrides the recorded commit (default: `git rev-parse HEAD`);
`--repo` overrides the repository root (default: `git rev-parse --show-toplevel`).
Input ids must match `[A-Za-z0-9][A-Za-z0-9._-]*`, must be unique, and may not
reuse a path.

To enforce determinism in CI, commit the bundle and check it instead of writing:

```sh
python3 tools/evidence/bundle.py ...same inputs... --check evidence/roadmap-bundle.json
```

`--check` is the determinism gate: it regenerates the bundle in memory and exits
non-zero with the first differing line when the committed file has drifted. A
green run therefore attests to the input bytes, the recorded commit, the
normalization, and the rendering all at once.

Exit codes: `0` success, `1` input/validation failure, `2` usage error.

## Check rendering regressions

After [setup and verification](../README.md#verify-changes), run a whole
directory at the pinned WPT revision. For example, these commands measure
CSS Nesting and compare the result with the saved cases.

```fish
target/debug/wpt_reftest_runner --tests .corpora/wpt/css/css-nesting --corpus-root .corpora/wpt --artifact-paths none --out target/reftests/css-nesting.json
python3 -B tools/evidence/reftest_ratchet.py evidence/reftests/css-nesting.json target/reftests/css-nesting.json
```

The Rust runner writes results even if a case fails. The Python check
returns a nonzero status on a regression. It checks names, suite, viewport,
policy, individual tolerances, and measured pixel differences. A missing
case or a lost pass blocks the run even if a different case improved.
Each rendered side records the number of classic scripts executed,
script errors, unsupported SVG elements and pixels that differ from the
configured canvas background. The gate rejects fewer executed scripts,
more errors or more unsupported elements on either side. It also rejects
a visible passing pair that turns blank on both sides, even if the images
still match. A blank match can be intentional, for example when testing
suppressed content. The pixel verdict remains separate. Old baselines
without these fields can be compared with a new run. Current results
must supply every counter for each rendered side.
For suites with pixel counts, the bundle detail separates measured
passes, unmeasured passes and pairs with no visible pixels on either
side. Per-side diagnostic totals include any successful half of a
partially rendered pair. Older reports without measurements keep their
original fields.

The runner still writes PNGs with `--artifact-paths none`. The receipt
contains their digests and omits paths to untracked files.

The [CI workflow](../.github/workflows/ci.yml) runs each CSS directory
named by a JSON file in [the baseline directory](../evidence/reftests/).
On pushes and pull requests, the Linux x86-64 job also compares each
previous baseline with the proposed one. Removing a suite or weakening a
baseline fails that check.

The [CSS Shadow host subset](../evidence/render/css-shadow-host.json)
is a separate diagnostic. The regression gate uses the full directory.

```fish
target/debug/wpt_reftest_runner --tests .corpora/wpt/css/css-shadow --filter host- --corpus-root .corpora/wpt --artifact-paths none --out target/reftests/css-shadow-host.json
```

## Check native Test262 execution

The Apple Silicon CI job runs the full `language/arguments-object`,
`language/statements/while`, `language/expressions/less-than`,
`language/expressions/modulus`, `built-ins/Array/from`, and the
`map`, `filter`, `every` and `some` directories under
`built-ins/Array/prototype` on all four tiers. To reproduce the first run locally, use the debug
runner built during workspace verification.

```fish
node tools/ci/provision-corpora.ts --test262-only --corpora-root .corpora --out target/test262-pins.json
target/debug/test262_runner --tests .corpora/test262/test/language/arguments-object --harness .corpora/test262/harness --tier all --jobs 3 --out target/test262-arguments-all.json
python3 -B tools/evidence/test262_ratchet.py evidence/test262-arguments-all.json target/test262-arguments-all.json
```

The [case check](../tools/evidence/test262_ratchet.py) requires every
interpreter case to pass, checks tier totals against `case_results`, and
rejects missing tests, harness errors, native failures, or lost native
passes. A case may move between direct emission and compiled loop entry.
Deoptimizations and unavailable tiers stay visible. The base revision's
reports are also checked against proposed replacements on pushes and pull
requests. These checks complement the interpreter totals in the bundle.

### Read the execution states

Each `case_results` cell covers all required strictness variants.
`interpreted` is a Tier 0 pass. A native pass requires the expected
completion in every variant, including the right phase and error type for
negative tests. `emitted` confirms a compiled leaf or region ran, which may
be a helper before an expected throw. It cannot identify which operator
ran natively. `osr` credits compiled loop execution in Tier 1 or Tier 3.
`deoptimized` and `unavailable` earn no pass. Check `failed` and `error`
cells for expectation mismatches and execution errors. An unavailable tier
can put a case in `divergent_cases` even when the executed tiers agree.

To investigate a case, look up `variant_traces[tier][filename]` and
compare the entries by `strict`. Check the selected function, `start_pc`
and `return_pc` against native entries and completed returns. A refusal
explains why compilation stopped. A guard exit identifies where execution
returned to the interpreter. A compiled region can also go unentered.
Count each file once across tiers when reporting [distinct native cases](STATUS.md#javascript-call-optimization).

In 18 local Apple Silicon diagnostic fixtures, including three deliberately
wrong expectations, nine cells passed via OSR. The reports recorded 20
compiled loops, 480 native entries, 480 native iterations and zero emulated
iterations. `cases_with_compiled_entries` counted 13 case-tier cells,
including partial runs and failed expectations. One 32-iteration loop
contributed 96 entries across two modes and two tiers after eight warmup
iterations per run. A loop reached only in non-strict mode contributed 48
entries across two tiers but earned no native pass when both modes were
required. Emulated iterations never count as native evidence.

## Accepted inputs

Each input is classified from its own structure — never from its file name — so
a renamed file still lands in the right suite and an unrecognized document is a
hard error rather than a silently skipped row.

| Suite | Producer | Format | Fields read |
| --- | --- | --- | --- |
| `wast` | `wast_runner` campaign harness | summary `.json` | `matched`, `total`, `failures`, `files`, `unimplemented` |
| `wast` | `wast_runner` campaign harness | `.jsonl` stream | per-row `matched`, `total`, `failures`, `unimplemented` (summed) |
| `html5lib` | `html5lib_runner` | report `.json` | `matched`, `totalRuns`, `tokenMismatches`, `errorMismatches`, `harnessErrors`, `diagnosticsIgnored`, `files` |
| `wpt` | `wpt_dom_runner` | report `.json` | `totals.subtests`, `totals.pass`, `totals.fail`, `totals.error`, `totals.unsupported`, `totals.files_selected`, `missing_apis` |
| `wpt` | `corpus_smoke wpt` | ratchet outcome `.json` | `current.directories.*.{passed,total}`, `baseline.directories.*.{passed,total}`, `excluded_directories`, `regressions`, `violations`, `passed` |
| `reftest` | `wpt_reftest_runner` | `aux-engine-wpt-reftest/1` | Per-case status, threshold, channel delta, per-side visible pixel, script and SVG counts, artifact digests and optional paths |
| `test262` | `test262_runner` | parity-matrix `.json` | `tiers.<tier>.passed`, `.total`, `.harness_errors`; full summary `case_count`, `divergent_cases`, `tier0_failures` |

Test262 rows use `tier0-interpreter` — the reference interpreter — because the
JIT tiers re-measure the same case ids and summing them would multiply-count
each case once per tier. When a report has no tier-0 row, the lexicographically
first tier label is used and recorded in `detail.tiers`.

The WPT report and the WPT ratchet outcome are different measurements of the
same suite: the report normalizes `totals.subtests`/`totals.pass` for one run,
while the ratchet outcome normalizes the `current` per-directory snapshot (the
`baseline` snapshot is the high-water mark it was compared against). They are
listed as separate roadmap rows, never summed.

`wast_runner` itself prints text; the summary/`.jsonl` shapes are what the
corpus campaign wraps around it. Both are accepted because they carry the same
counters, and a summary plus its stream give two independent provenance rows
(they are listed separately, never summed).

Validation is strict on purpose: a missing required counter, a negative or
boolean counter, `passed > total`, non-UTF-8 bytes, malformed JSON (with line
number), an empty `.jsonl` stream, or an unrecognized schema all fail the run
instead of shrinking the roadmap silently. Evidence that contradicts itself is
also rejected:

- a ratchet that claims `passed: true` while carrying regressions or violations
  (or the reverse);
- a ratchet regression that is not a strict pass-count drop;
- a Test262 `case_count` that disagrees with the selected tier's execution
  count, or a `tier0_failures` list whose length disagrees with
  `tier0.total - tier0.passed`.

## Bundle schema (version 1)

Generator version 3 includes separate digests for inputs and rendering
artifacts. A bundle contains `commit`, `commit_short`, `generator`,
`generator_version`, `schema`, `inputs`, `inputs_sha256`, `artifacts_sha256`,
`roadmap`, `summary`, and `bundle_sha256`. Each roadmap row records the
source ID and path, suite, format, passed, total, remaining, harness errors,
coverage, status, and suite-specific details.

To inspect the current format locally, build a bundle from the saved results.

```fish
python3 -B tools/evidence/bundle.py --input color=evidence/reftests/css-color.json --input nesting=evidence/reftests/css-nesting.json --out target/render-bundle.json
```

- `coverage_permille` is integer per-mille coverage (`passed * 1000 // total`),
  so no float formatting can drift between platforms.
- `status` is `complete` (`passed == total`), `partial`, `none` (`passed == 0`),
  or `empty` (`total == 0`).
- `harness_errors` is the suite's own harness-error count, or `null` where the
  suite has no such notion (Wasm asserts against the script, it does not run a
  harness).
- `detail` keeps the suite-specific counters so a review can tell real
  mismatches from unimplemented capabilities. For a WPT ratchet row it also
  carries the `baseline_*` counts, so the delta against the high-water mark is
  visible without the baseline file; `ratchet_passed` is `1`/`0` and
  `harness_errors` is the structural-violation count.
- `roadmap` follows the fixed suite order `wast`, `html5lib`, `wpt`, `test262`,
  `reftest`, then id order. `inputs` is ordered by id.
- `bundle_sha256` is the SHA-256 of the canonical body (`sort_keys=True`,
  compact separators, UTF-8) **without** the digest field, so consumers can
  re-derive it.

## Determinism contract

Two runs at the same commit over the same bytes produce byte-identical output:

- no timestamps, host names, absolute paths, or environment values are
  recorded; `path` is repository-relative and inputs outside the repository are
  rejected;
- inputs sort by id, roadmap rows sort by suite order then id;
- object keys are sorted, the file uses two-space indent and a trailing newline;
- the digest covers the canonical body, not the pretty-printed file;
- a ratchet row is derived only from the `current` snapshot plus its own
  regression/violation counts, so it does not inherit any float
  `pass_percent` formatting from the producer.

## Tests

```sh
python3 -m unittest discover -s tools/evidence -p "test_*.py" -v
```

Tests cover the seven input shapes, validation failures, determinism,
artifact hashing, path containment, CLI behavior, and per-case rendering
regressions. A render report counts executed pairs and records skipped
pairs separately. WPT DOM subtests and reftests stay in distinct suites.

Fixtures live in `tools/testing/fixtures/evidence/` and are byte-shape samples
of what each runner writes, so runner schema drift surfaces in these tests.

## Known limits

- Discovery is explicit: every evidence file is passed with `--input`, so the
  bundle never depends on directory scan order or on which artifacts happen to
  be present on the machine.
- Only the suites listed above are modeled. A future suite needs a classifier
  arm, a normalizer, and a fixture here; the CLI rejects anything unrecognized
  until then.
- A raw `wpt.fyi` report (`run_info`/`results`) is not accepted directly: it
  carries no pass/fail denominator until the ratchet scores it, so run
  `corpus_smoke wpt` and bundle its ratchet outcome instead.
- The parse-only smoke outputs (`wasm-parse`, `html5lib-parse`,
  `test262-parse`) report file/case availability, not conformance, so they are
  not roadmap rows.
- `wast_runner` does not write JSON itself. Producing the summary/`.jsonl`
  evidence stays the campaign harness's job; this tool only normalizes it.
