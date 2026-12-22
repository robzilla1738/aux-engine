# Aux Engine Preview CPU Moonshot — Qualification Harness (Node T / Node Q)

Deterministic local HTTP fixtures, pinned GUI journey manifest, and alternating baseline-vs-candidate qualification runner anchored on **Node B** (`d234bc14e96ea97393f27375b158c25908fd2c9b`).

## Contents

- `journeys-manifest.json` (`aux-engine/preview-cpu-journeys@1`) — All 14 pinned CPU qualification journeys with strict, immutable gates:
  - Static New Tab + settled image-heavy HTTP page + unchanged static control + unrelated live control (`rust-lang.org`): `<= 1.0%` tree CPU, `0` settled page renders/presents.
  - Live Aux homepage (`https://withaux.com`) and reduced local HTTP fixture (`/aux-trigger-reduced`) — **reported separately**: static gate (`<= 1.0%`) when settled, or `<= 10.0%` mean tree CPU and `>= 90%` reduction vs reproduced ~100% baseline when visibly animating.
  - Hidden tab (behind quiet foreground control) and minimized window without media: `<= 0.5%` mean tree CPU, `0` hidden page paints, immediate valid first visible frame on restore.
  - Active scrolling, delayed image/CSS/timer arrival, no-op vs mutating `rAF`, finite vs infinite CSS animations, sticky header, caret/typing, SPA `pushState`, zoom, and resize: `>= 99%` 60 Hz on-time frames, `<= 50 ms` p95 input-to-visible response (with honest 120 Hz miss tracking).
- `fixture_server.py` — Zero-external-network local HTTP fixture server (`127.0.0.1:<port>`) generating valid PNGs, delayed CSS/images, and every controlled comparison mode.
- `qualify.py` — Alternating A/B qualification runner (`15s` warmup + `3 × 60s` trials per condition, raw 1s samples, exact `tree_cpu_pct = 100 * summed_process_cpu_secs / elapsed_secs` including live descendants and exited worker PIDs, GPU/wakeups/RSS/energy/system-contention tracking, 10-minute repeated nav+scroll+tab-switch soak, opt-in `--enable-trace` consuming frozen `AUX_CPU_TRACE_JSON` / `aux-engine/cpu-trace@2` (`@1` is still accepted) [OFF by default in final timing runs], and `--self-verify`).
- `test_qualify.py` — Deterministic unit tests verifying the harness catches BOTH deliberate redundant redraws AND frozen animations.
- `crates/ae-shell/tests/preview_cpu_journeys.rs` — Rust integration tests extending `binary_window_presents_idle_animation_frames` with local HTTP fixtures and native `ae-shell window` GUI journeys.

## One-Line Reproduction Commands

### 1. Fast Harness & Self-Verification (Zero WindowServer / Zero External Network)
```bash
python3 -m unittest evidence/perf/preview-cpu/test_qualify.py && python3 evidence/perf/preview-cpu/qualify.py --self-verify
```

### 2. Full Alternating Node Q Qualification (Baseline Node B `.app` vs Candidate `.app` + 10-Minute Soak)
```bash
python3 evidence/perf/preview-cpu/qualify.py \
  --baseline-app /path/to/baseline-d234bc14e/Aux\ Engine\ Preview.app \
  --candidate-app /path/to/candidate/Aux\ Engine\ Preview.app \
  --baseline-sha d234bc14e96ea97393f27375b158c25908fd2c9b \
  --candidate-sha "$(git rev-parse HEAD)" \
  --warmup-secs 15 \
  --trial-secs 60 \
  --trials 3 \
  --soak-secs 600 \
  --out evidence/perf/preview-cpu/qualification-report.json
```

### 3. Native macOS WindowServer Rust GUI Journeys (`crates/ae-shell/tests/preview_cpu_journeys.rs`)
```bash
cargo test --release -p ae-shell --test preview_cpu_journeys -- --ignored --nocapture
```
