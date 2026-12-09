# Evidence Bundle Generator

`tools/evidence/bundle.py` collects the conformance evidence JSONs the test
runners emit (Wasm `wast`, `html5lib-tests`, WPT DOM report and WPT ratchet,
Test262 parity matrix and full summary) into one deterministic roadmap bundle:
normalized `passed`/`total` counts per suite, provenance (`sha256` + size for
every input), and the commit the measurement belongs to.

Spec: [SPEC.md §24](../SPEC.md#24-testing-differential-oracles-and-fuzzing)
requires the conformance suites to run continuously and to publish their state.
[ROADMAP-EXECUTION-GRAPH.md §1](./ROADMAP-EXECUTION-GRAPH.md#integrated-implementation-evidence-2026-12-02)
records those measurements as prose; this bundle is the machine-readable form
that a milestone review can hash and diff.

## Usage

Run from the repository root (paths in `--input` are resolved against the
repository root, so the command also works from anywhere):

```sh
python3 tools/evidence/bundle.py \
    --input wast=evidence/wast-final.summary.json \
    --input html5lib-tree=evidence/html5lib-tree.json \
    --input wpt-dom=evidence/wpt-dom.json \
    --input wpt-ratchet=evidence/wpt-ratchet.json \
    --input test262=evidence/aux-test262-full.json \
    --out evidence/roadmap-bundle.json
```

That is the full evidence set: Wasm and html5lib normalization, the live WPT
DOM report, the WPT ratchet outcome, and the Test262 full summary. Any subset
is also valid; the bundle records exactly the inputs it was given.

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

```json
{
  "schema": 1,
  "generator": "aux-engine/evidence-bundle",
  "generator_version": 2,
  "commit": "0123456789abcdef0123456789abcdef01234567",
  "commit_short": "0123456789ab",
  "inputs": [
    {
      "id": "wast",
      "path": "evidence/wast-final.summary.json",
      "suite": "wast",
      "format": "summary",
      "bytes": 1204,
      "sha256": "…"
    }
  ],
  "roadmap": [
    {
      "id": "wast",
      "suite": "wast",
      "path": "evidence/wast-final.summary.json",
      "format": "summary",
      "passed": 65492,
      "total": 65492,
      "remaining": 0,
      "harness_errors": null,
      "coverage_permille": 1000,
      "status": "complete",
      "detail": { "failures": 0, "files": 259, "unimplemented": 0 }
    },
    {
      "id": "wpt-ratchet",
      "suite": "wpt",
      "path": "evidence/wpt-ratchet.json",
      "format": "ratchet",
      "passed": 1992,
      "total": 3980,
      "remaining": 1988,
      "harness_errors": 0,
      "coverage_permille": 500,
      "status": "partial",
      "detail": {
        "baseline_directories": 2,
        "baseline_passed": 1980,
        "baseline_total": 3960,
        "directories": 2,
        "excluded_directories": 1,
        "ratchet_passed": 1,
        "regressions": 0,
        "violations": 0
      }
    }
  ],
  "summary": {
    "inputs": 5,
    "suites": { "wast": 1, "html5lib": 1, "wpt": 2, "test262": 1 }
  },
  "bundle_sha256": "…"
}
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
  then id order. `inputs` is ordered by id.
- `bundle_sha256` is the SHA-256 of the canonical body (`sort_keys=True`,
  compact separators, UTF-8) **without** the digest field, so consumers can
  re-derive it.
- `generator_version` is `2`; version 1 did not normalize the WPT ratchet or the
  Test262 full-summary counters. The schema field set is unchanged, so a
  version-1 consumer still reads a version-2 bundle.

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

52 tests cover schema classification for all six input shapes (wast summary,
wast stream, html5lib report, WPT DOM report, WPT ratchet outcome, Test262
parity matrix), every validation failure (missing/negative/boolean counters,
`passed > total`, non-UTF-8, malformed JSON line numbers, empty streams, missing
tiers, tier selection and fallback, ratchet claim/regression/violation
contradictions, Test262 `case_count` and `tier0_failures` cross-checks), byte
determinism, input-order independence, digest recomputation, roadmap ordering
and per-mille/status math, repository-path containment, duplicate id/path
rejection, and the CLI (`--out`, repeat-run byte identity, `--check` drift on
the bundle and on an input file, missing-bundle reporting, exit codes, commit
validation).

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
