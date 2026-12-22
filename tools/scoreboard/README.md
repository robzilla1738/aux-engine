# Moonshot 05 Scoreboard

Deterministic scoreboard and generated status for Aux Engine.

## Commands

From the repository root:

```sh
# Regenerate the machine-readable dashboard and docs/STATUS.md.
node tools/scoreboard/cli.ts generate

# Regenerate in memory, reject receipt regressions and stale STATUS.md.
node tools/scoreboard/cli.ts check

# Compare current receipts against baselines from a base revision (CI does this
# on pull requests and pushes so edits to a baseline receipt cannot hide a
# regression).
node tools/scoreboard/cli.ts check --out target/scoreboard/dashboard.json --baseline-ref HEAD

node --test tools/scoreboard/scoreboard.test.ts
```

`--root DIR` and `--tip-sha <40-hex>` are available for tests and offline runs.
`--out` defaults to `evidence/moonshot05/scoreboard-dashboard.json` for
`generate` and is unset for `check` unless passed. `check` exits nonzero on any
receipt-backed regression, any recognized-but-malformed receipt, or a stale
`docs/STATUS.md`.

## Inputs

The loader scans `evidence/**/*.json` and `evidence/**/verify*.log`, classifies
receipts by their own schema/shape, and ignores unrelated JSON. Existing
receipts it understands:

- `aux-engine-wpt-reftest/1` reftest receipts
- Test262 tier reports (`tiers` + `case_results`)
- `aux-engine/wpt-idlharness/2` IDL harness reports
- `aux-engine/wpt-dom-testharness` / testharness report totals
- WPT rows reports (`suite: wpt/...`)
- `aux-engine/compat-lab-report@1` compatibility lab reports
- `aux-engine/native-journey-report@1` / `@2` native journey reports
- `aux-engine/interaction-fixtures-report@1` interaction fixtures
- `aux-engine-perf-lab/1` deterministic local perf lab
- `aux-engine/preview-perf-rss-report@1` performance/RSS reports
- `verify*.log` `cargo xtask verify` logs
- `aux-engine/verify-receipt/1` structured verify receipts
- `aux-engine/moonshot05-receipt/1` Moonshot 05 receipts

New Moonshot 05 receipts live under `evidence/moonshot05/`. Schema
`aux-engine/moonshot05-receipt/1`:

```json
{
  "schema": "aux-engine/moonshot05-receipt/1",
  "gate": "gate-id",
  "title": "Human title",
  "category": "ci | conformance | benchmark | performance | corpus | security",
  "status": "pass | fail | pending",
  "engineSha": "<40 lowercase hex, optional>",
  "recordedAt": "<ISO-8601 string, optional>",
  "summary": "Optional human summary",
  "baselinePath": "evidence/... (optional explicit regression baseline)",
  "counts": { "passed": 0, "failed": 0, "errors": 0, "skipped": 0, "total": 0 },
  "numbers": [
    {
      "id": "unique.metric.id",
      "label": "Metric label",
      "value": 0,
      "unit": "unit",
      "direction": "higher-is-better | lower-is-better | informational",
      "section": "conformance | benchmarks | pageLoad | performance | ci"
    }
  ],
  "checks": [{ "id": "check-id", "status": "pass | fail | pending", "detail": "..." }],
  "failures": [
    {
      "id": "failure-id",
      "detail": "What failed",
      "testsBlocked": 1,
      "sitesBlocked": 0,
      "priority": false,
      "owner": "lane-owner"
    }
  ]
}
```

A `pass` receipt with a failed check or non-zero `failed`/`errors`/`skipped`/`unrun`/`manual`
counts is rejected as a parse error. Scoreboard v2 computes every verdict from
receipt data (never trusting runner labels) across distinct states: `pass`,
`fail`, `unrun`, `stale`, `inconclusive`, and `unmeasured` (plus `pending` if
present). A `pass` requires `aux-engine/receipt/2`, a clean SHA matching the
tip or an ancestor with unchanged gate `inputPaths`, `selection.kind=full`,
`skip=unrun=manual=0`, and reconciled sums and diagnostics. Receipts without an
`engineSha` report `tipMatch: "missing"` and cannot pass; legacy non-v2 or
outdated passing receipts become `stale`. Gates lacking a checked-in negative
control (frame pacing, memory, and energy until `TRUTH-16`/`17`/`18`) stay
`unmeasured`. Every row in `SPEC.md` §1 has a dedicated gate in `STATUS.md`.

Multiple receipts for one gate are ordered by schema (`aux-engine/receipt/2`
first), tip freshness, newest `recordedAt` timestamp, and path — never by pass
count or denominator size.

## Regression rules

Regressions compare the selected current receipt against a recorded baseline:
explicit `baselinePath` first, then committed baseline evidence (and, with
`--baseline-ref`, the base revision's copy of baseline receipts). Blocking
checks include whole-corpus denominator shrink, decreased passes, increased
failures/errors/skips, lost reftest/Test262/subtest passes, reftest policy or
viewport changes, widened reftest thresholds or pixel budgets, increased pixel
differences/channel deltas/script errors, new size mismatches, regressed checks,
and regressed directional metrics. Exclusions, tolerances, timeouts, and budgets
are never adjusted by the scoreboard.

## Failure ranking

Every failure from the selected current receipts is included in
`failureQueue`, ranked by `testsBlocked` descending, then `sitesBlocked`
descending, then failure id. The generated `docs/STATUS.md` shows the top 50 and
points to the machine-readable JSON for the complete queue.
