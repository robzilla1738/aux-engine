# Comparison Harness v2 (`TRUTH-12`)

Paired, interleaved comparison harness implementing ROADMAP §9. It replaces
every performance claim previously drawn from `tools/perf/replay-bench.ts`.

## Design

- **Same driver, same endpoints:** One W3C WebDriver Classic HTTP client
  (`webdriver.ts`) drives both pinned Chrome for Testing (via pinned
  `chromedriver`, fresh profile, default flags) and Aux Engine
  (`ae-shell-headless webdriver`).
- **Interleaved ABBA blocks:** `generateAbbaSchedule` alternates launches in
  `ABBA` order with seeded page shuffling per launch.
- **Statistics (`stats.ts`):** Per-page paired log ratios, corpus geometric mean,
  two-level cluster bootstrap 95% CI (resampling pages and launches),
  tie-corrected Mann-Whitney U test, `p50`/`p75`/`p95`, worst 10 pages, and
  §9.1 item 7 claim words (`faster`, `slower`, `parity`, `inconclusive`).
- **Anti-gaming:** Missing Performance API entries stay `null`, never `0`.
  Clean-tree runs emit `aux-engine/receipt/2` sidecars without storing
  `verdict`.

## Usage

```sh
# Unit tests
node --test tools/perf/compare/compare.test.ts

# A/A host fitness check (Chrome vs Chrome; exits 1 if 95% CI exceeds ±2%)
node tools/perf/compare/cli.ts --mode aa --headless --launches 4 --runs-per-page 2 --out /tmp/aa.json

# Red-first negative control (injects real sleep on candidate leg; must classify 'slower')
node tools/perf/compare/cli.ts --mode negative-control --headless --launches 4 --runs-per-page 2 --inject-sleep-ms 60 --out /tmp/neg.json

# Aux vs pinned Chrome comparison against a committed plan
node tools/perf/compare/cli.ts --mode compare --headless --plan plan.json --aux-bin target/release/ae-shell-headless --out /tmp/compare.json
```
