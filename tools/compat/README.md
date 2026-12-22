# Chromium differential suite

Run `pnpm compat` from the repository root after `pnpm install --frozen-lockfile`
and full corpus provisioning with
`node tools/ci/provision-corpora.ts --corpora-root .corpora --out .corpora/report.json`.
The workspace-only command omits the browser. The runner checks the
installed Chrome for Testing version against [the pin](../../corpus-pins.toml)
and uses local documents without a server. Supported oracle builds are macOS
arm64 and Linux x64. Both engines capture the top 800 × 600 CSS pixels at 1×.

Each run writes to a fresh directory under `target/compat/`. Open
`summary.json` for per-page outcomes, render times in microseconds, diagnostics,
nonwhite pixel counts, differing pixel counts and maximum RGBA channel delta.
The runner saves both screenshots and highlights differing pixels in pink in
the diff PNG. Font rendering depends on the host. Compare runs on the same host.

Add a self-contained HTML file in `fixtures/pages/` to measure a page.
The suite exits nonzero for any disagreement. A blank image on either side
fails even if the pixels match. Timeouts, script exceptions and failed resources
take precedence over pixel differences. Files in `fixtures/controls/` use their
basename as the expected outcome and validate the classifier separately.

For a single snapshot, use
`target/debug/ae-shell-headless render page.html out.png --width 800 --height 600 --report out.json`.
Supplying a height selects a fixed viewport. Omit it to capture the document.

## Live-site compatibility lab (`live-lab.ts`)

Run the pinned 100-site differential benchmark (`evidence/compat-lab/corpus-100.json`)
comparing `ae-shell-headless` against Chrome for Testing at desktop (`1280x800`) and
narrow (`390x844`) viewports:

```sh
CARGO_TARGET_DIR=/Volumes/1TB/aux-engine/target-compat-lab \
TMPDIR=/Volumes/1TB/aux-engine/target-compat-lab/tmp \
node tools/compat/live-lab.ts --priority-only --label baseline-priority-20
```

Flags:
- `--corpus <file>`: site list to run (defaults to `evidence/compat-lab/corpus-100.json`).
- `--priority-only`: run only the 20 priority sites.
- `--sites id1,id2`: run a comma-separated subset of site IDs or URLs.
- `--out-dir <dir>`: output directory for screenshots, heatmaps, and `dashboard.html` (defaults to `$CARGO_TARGET_DIR/runs/<label>`, or `target-compat-lab/runs/<label>` when that variable is unset).
- `--label <name>`: name of the run, used in its default output directory and reports.
- `--save-evidence <path.json>`: write compact telemetry/metrics summary JSON (without binary PNGs) into `evidence/compat-lab/`.
- `--compare <baseline.json>`: compare results against a prior baseline JSON (defaults to `evidence/compat-lab/baseline-100-2026-12-15.json` when present) and render before/after deltas in `dashboard.html`.
- `--timeout-ms <ms>`: per-render timeout budget (default `35000`).
- `--concurrency <n>`: concurrent site workers (`1`–`8`, default `3`).

Scoring separates network availability, bot challenges/auth walls, meaningful rendering
(rejecting blank/single-color/logo-only/zero-text/consent-only canvases), visual
fidelity (SSIM, edge similarity, quadrant coverage, color histogram, MAE), and
interactive usability while keeping all 100 sites in the denominator.

## Versioned task-based scoring (`task-scoring.ts`) & pinned 100-site journeys (`journey-lab.ts`)

- Legacy `v1-legacy` scoring in `tools/compat/scoring.ts` is preserved verbatim.
- `tools/compat/task-scoring.ts` adds the `v2-task-based` scoring series reported alongside
  `v1-legacy` on identical inputs (preserving all 100 sites in `allSites` and reporting
  `matchedReachable` separately).
- `evidence/compat-lab/journeys-100.json` pins 100 safe, non-destructive user journeys
  aligned 1:1 with `corpus-100.json`. Validate against Chrome for Testing with:
  `node tools/compat/journey-lab.ts --concurrency 6 --save-evidence evidence/compat-lab/journeys-100-chrome-validation-YYYY-MM-DD.json`
- `tools/compat/native-report.ts` defines the `aux-engine/native-journey-report@1`
  and `@2` schemas for real native window (`ae-shell`) journey results, ingested and displayed
  separately from headless scores in `tools/compat/dashboard.ts`.
- `tools/compat/native-journey-lab.ts` translates pinned tasks from `journeys-100.json`
  into `ae-shell window --script` journeys (supporting `--all`, `--batch <offset:limit>`,
  `--resume <report.json>`, `--headless-report <report.json>` overlap reporting, and
  POSIX process-group cleanup) and writes `aux-engine/native-journey-report@2` evidence,
  scored both ways (`v1-native-legacy` and `v3-strict`).
- Run scoring and manifest verification tests with:
  `node --test tools/compat/compat-scoring.test.ts`

## Controlled interaction fixtures & preview perf/RSS lab

- `node tools/compat/interaction-lab.ts`: runs the 5 controlled local interaction
  fixtures in `tools/compat/interaction-fixtures/` (`forms`, `links`, `focus`,
  `scroll`, `spa-state`) against Chrome for Testing CDP and `ae-shell-headless`,
  saving results to `evidence/compat-lab/interaction-fixtures-baseline-2026-12-15.json`.
- `node tools/compat/perf-rss-lab.ts`: measures cold/warm launch, native window
  startup & idle CPU (`ae-shell window`), multi-process `ae-shell replay`, peak RSS
  vs Chrome for Testing on the same host, and a 500-op stability stress test,
  saving results to `evidence/compat-lab/perf-rss-baseline-2026-12-15.json`.
