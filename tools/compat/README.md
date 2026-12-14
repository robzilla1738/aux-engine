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
