# WPT DOM-06 release run and Chrome 160 parity — 2026-12-22

All runs on Linux x86-64 (Boat.dev VM, `virtualized: true`), release
`wpt_dom_runner`, pinned WPT revision from `corpus-pins.toml`.

## Receipts

* `wpt-dom-<dir>-full.json` (+ `.receipt.json` sidecars): full-selection
  release runs of `dom/collections`, `dom/lists`, `dom/traversal`,
  `dom/ranges`, `dom/nodes` via `wpt_dom_runner --tests .corpora/wpt/dom/<dir>
  --corpus-root .corpora/wpt`.
* `wpt-dom06-harness.receipt.json.gz` (+ sidecar):
  `tools/conformance/wpt_harness.py --select-source` over the same five
  directories, `--runner-dir target/release --jobs 8 --timeout-ms 180000`.
  The 180 s per-file budget (vs the 10 s crashtest default) lets the large
  generated matrices (`Range-mutations-*`, `Range-insertNode`,
  `Range-surroundContents`) run to completion; it only extends measurement,
  never relaxes a pass condition.
* `wpt-dom06-chrome160-comparison.json`: the same harness in
  `--compare-results` mode against the TRUTH-30 Chrome 160 reference
  (`evidence/conformance/chrome/run1.wptreport.json.gz`). Its
  `regression_details` array is the complete list of subtests Chrome 160
  passes and Aux does not.

## Direct runner totals (subtests)

| directory | pass | total | fail | error | unsupported |
|---|---:|---:|---:|---:|---:|
| collections | 59 | 60 | 0 | 0 | 1 |
| lists | 189 | 189 | 0 | 0 | 0 |
| traversal | 1,606 | 1,609 | 3 | 0 | 0 |
| ranges | 44,496 | 44,708 | 6 | 0 | 206 |
| nodes | 12,139 | 14,113 | 1,706 | 12 | 256 |

## Chrome 160 parity (subtests Chrome passes, Aux does not)

| directory | Chrome-pass | Aux misses | main buckets |
|---|---:|---:|---|
| collections | 59 | 1 | one `HTMLCollection-live-mutations.window` row |
| lists | 188 | 2 | single-subtest name-mapping rows in the harness pipeline |
| traversal | 1,610 | 4 | 2 × cross-realm `TreeWalker` (single-realm harness), 2 others |
| ranges | 44,720 | 264 | tentative `OpaqueRange` API (~170), nonstandard `Range.expand` (13), tentative shadow-range tests, 25 `compareBoundaryPoints` rows whose Chrome subtest names embed `-0` |
| nodes | 15,905 | 4,335 | `.xht`/XHTML test files the runner cannot load (1,975 + 35), `Document-createElementNS` validation (393), `characterSet` normalization (636), `.https.` variants without wptserve (271), `processing-instruction` attributes (271), misc |

Overall: 57,887 / 62,482 reference subtests matched (92.6%).
