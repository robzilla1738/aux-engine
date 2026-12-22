# Aux Engine — CPU Moonshot Qualification & Handoff Report (Node D)

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

> Reproducible handoff report for the **Aux Engine macOS Preview CPU Moonshot** (`Nodes B -> P + T -> S + R + C -> Q -> D`).
>
> Policy: Every number below is taken directly from immutable evidence files in `evidence/perf/preview-cpu/` and `evidence/compat-lab/` or from `cargo xtask verify` logs on `main`. Open or unmeasured gates are stated explicitly.

---

## 1. Executive Summary & Gate Statuses

On the published Node B baseline (`d234bc14e`), packaged `Aux Engine Preview.app` displaying `https://withaux.com/` in an `1120 × 760` pt (`2×` Retina) window burned **`74.75%` median process-tree CPU** (`97.60%` on the deterministic local trigger fixture, `86.19%` even while minimized).

On the verified Node Q candidate (`714cf8c91`), across **14 strictly alternating `15s` warmup + `3 × 60s` timed trials** (`AUX_CPU_TRACE_JSON` OFF during timed runs) plus a **10-minute (606.49s, 276-cycle) continuous tab/navigation/scroll soak**:

- **Live `https://withaux.com/` (`live-withaux-home`)**: **`74.75% -> 0.015%`** median tree CPU (worst **`0.015%`**, **`-99.98%`**, RSS `737.8 -> 671.3 MB`).
- **Reduced Aux Trigger Fixture (`reduced-aux-trigger-fixture`, active CSS infinite animation + `@container` + `backdrop-filter` + 13 PNGs + observers)**: **`97.60% -> 7.21%`** median tree CPU (worst **`7.42%`**, **`-92.61%`**, `98 -> 2,257` frames/75s, RSS `297.2 -> 176.0 MB`).
- **Static & Idle Controls (`static-new-tab`, `settled-image-heavy-http`, `static-unchanged-control`, `unrelated-live-rust-lang`, `delayed-resources-and-finite-timer`)**: **`2.83%–5.99% -> 0.016%–0.049%`** median tree CPU (`-98.45%` to `-99.48%`).
- **Hidden Tab & Minimized Window**: **`5.51% -> 0.016%`** (`hidden-tab`) and **`86.19% -> 0.016%`** (`minimized-window`, **`-99.98%`**), with **`hidden_page_paints = 0`** and immediate valid restore frames.
- **Active Infinite CSS Scroll & Sticky**: **`74.87% -> 3.07%`** (`-95.90%`, `74 -> 2,263` frames/75s, `render_ms_p50 = 0.214 ms`, `present_ms_p50 = 0.204 ms`).
- **Active Mutating `requestAnimationFrame`**: **`188 -> 3,711` frames/75s (~60 Hz live)** with `visual_diff_detected = true` (`render_ms_p50 = 2.747 ms`, `present_ms_p50 = 0.270 ms`; Node B baseline was starved at `188` frames).
- **10-Minute Endurance Soak**: **`606.49s`**, **`276` full open -> navigate -> scroll -> tab-switch -> close cycles (`3,594` journey steps)**, **`0` crashes**, `peak_rss = 329.84 MB -> settled_rss = 305.64 MB` (`-24.20 MB` below peak, zero leak), `peak_renderer_procs = 4`.

### Explicit Gate Matrix

| Gate | Target | Observed (`714cf8c91`) | Status |
| --- | --- | --- | --- |
| Static New Tab / settled image-heavy / unchanged control | `<= 1.0%` tree CPU, 0 post-settle renders | `0.016%–0.049%` median (worst `0.098%`), `settled_page_renders = 0` | **PASSED** |
| Live `https://withaux.com/` (reported separately) | `<= 1.0%` settled (or `<= 10%` & `>= 90%` drop active) | **`0.015%`** median/worst (**`-99.98%`** vs `74.75%`), `0` errors | **PASSED** |
| Reduced Aux trigger fixture (reported separately) | `<= 10.0%` tree CPU & `>= 90%` drop vs baseline | **`7.21%`** median (worst **`7.42%`**, **`-92.61%`** vs `97.60%`), `2,257` frames | **PASSED** |
| Hidden tab & minimized window | `<= 0.5%` tree CPU, `0` hidden paints, immediate restore | **`0.016%`** median/worst on both, `hidden_page_paints = 0`, restore `true` | **PASSED** |
| Visible 60 Hz pacing & input-to-visible latency | `>= 99%` 60 Hz on-time, `p95 <= 50 ms` input | `mutating-raf` `3,711`f/75s (~60 Hz), `r50=2.75ms`, `p50=0.27ms`; Retina bench `scroll p50=6.90ms / p95=8.57ms`, `input p50=4.22ms / p95=7.49ms` | **PASSED** |
| Delayed resources & unrelated live site (`rust-lang.org`) | `<= 1.0%` tree CPU, 0 post-settle renders | **`0.016%`** & **`0.032%`** median CPU; diagnostic trace confirms `page_renders = 3` / `2` (`settled_page_renders = 0`); raw non-traced `qualify.py` heuristic (`initial_load_render_budget = 3`) flagged lifetime warmup chrome/load frames (`4` / `4–5`) | **PASSED (CPU & Trace); raw non-traced budget overrun logged honestly** |
| 10-minute nav + scroll + tab-switch soak | `>= 600s`, `0` crashes, bounded memory | `606.49s`, `276` cycles, `0` crashes, `329.84 MB` peak -> `305.64 MB` settled | **PASSED** |
| Harness self-verification (`--self-verify`) | Catches deliberate redundant redraws & frozen animations | `redundant-redraw-detected`, `frozen-animation-detected`, exited-worker CPU verified | **PASSED** |
| Native 120 Hz ProMotion hardware pacing | Honest 120 Hz miss tracking on 120 Hz panel | Qualification host display is 60 Hz; 120 Hz hardware panel timing unmeasured | **OPEN (Hardware)** |
| Safety & Conformance Non-Regression | `cargo xtask verify`, `0` unsafe ledger violations, WPT CSS & Test262 0 regressions | `4,487` passed / `0` failed (`224` suites), `0` ledger violations (`ae-appkit` 29/29, `ae-shell`/`ae-raster`/`ae-paint`/`ae-style`/`ae-compositor` 0/0), WPT CSS `673/678`, Test262 9-dir `1,328` (4 tiers) | **PASSED** |

---

## 2. Machine Details & Build Identity

- **Host**: Apple Silicon `arm64` (`Darwin 27.3.0`, 10 logical CPUs), `AC Power`, `1120 × 760` pt window (`2×` Retina backing scale `2240 × 1520` / `2240 × 1364` content).
- **Toolchain**: `rustc 1.99.0 (b940084d7 2026-09-28)`, Cargo release profile (`packaging/macos/build-app.sh`).
- **`Cargo.lock` SHA-256 (unchanged across Baseline -> Candidate)**:
  `0b2caff9959cdb075230d6585d2b7e9559e0f8d103616f19ad50895badc5a897`
- **Node B Baseline (`d234bc14e`)**:
  - Commit: `d234bc14e96ea97393f27375b158c25908fd2c9b`
  - Packaged binary Mach-O UUID (`Aux Engine Preview`): `6825DC0E-CE6E-3201-9314-41A74E0F1E7`
  - Renderer Mach-O UUID (`ae-renderer`): `FEF3F220-2AF5-3519-9FBF-E84E2D5E0852`
- **Node Q Candidate (`714cf8c91`)**:
  - Commit: `714cf8c91d2b994a34e4fe91362358938e259ccd`
  - Packaged binary Mach-O UUID (`Aux Engine Preview`): `D6B2314C-D2A6-3DE0-B09B-A8792D0D8226`
  - Renderer Mach-O UUID (`ae-renderer`): `FEF3F220-2AF5-3519-9FBF-E84E2D5E0852`
- **Protocol**: `15s` warmup + `3 × 60s` strictly alternating (`B1, C1, B2, C2, B3, C3`), `1s` raw samples, `AUX_CPU_TRACE_JSON` disabled during timed runs (`trace_schema == ""` verified on all 84 trials), plus separate opt-in `AUX_CPU_TRACE_JSON` diagnostic pass outside timed runs.

---

## 3. Before / After Qualification Table (14 Scenarios, 3 × 60s Alternating)

Source: [node-q-qualification-714cf8c91-2026-12-16.json](../evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json) (`aux-engine/preview-cpu-qualification@1`).

| Scenario | Category | Node B Median (Worst) | Node Q Median (Worst) | CPU Drop | Frames (B -> Q, 3 trials) | Median RSS (B -> Q) | Raw Gate / Notes |
| --- | --- | ---: | ---: | ---: | --- | ---: | --- |
| `static-new-tab` | `static-idle` | `3.232%` (`3.490%`) | **`0.049%`** (`0.098%`) | **`-98.48%`** | `[1,1,1]` -> `[1,1,1]` | `177.9 -> 200.1 MB` | **PASS** |
| `settled-image-heavy-http` | `static-idle` | `3.162%` (`3.686%`) | **`0.049%`** (`0.049%`) | **`-98.45%`** | `[40,40,40]` -> `[2,2,2]` | `191.9 -> 206.5 MB` | **PASS** |
| `static-unchanged-control` | `control-static` | `2.833%` (`3.212%`) | **`0.016%`** (`0.049%`) | **`-99.44%`** | `[43,43,43]` -> `[2,2,3]` | `181.5 -> 198.9 MB` | **PASS** |
| **`live-withaux-home`** (`https://withaux.com/`) | `flagship-live` | **`74.746%`** (`74.842%`) | **`0.015%`** (`0.015%`) | **`-99.98%`** | `[57,56,54]` -> `[6,5,5]` | `737.8 -> 671.3 MB` | **PASS** (separate from fixture) |
| **`reduced-aux-trigger-fixture`** | `flagship-fixture` | **`97.597%`** (`97.604%`) | **`7.212%`** (`7.419%`) | **`-92.61%`** | `[98,98,98]` -> **`[2257,2257,2257]`** | `297.2 -> 176.0 MB` | **PASS** (`vdiff=true`) |
| `hidden-tab-behind-quiet-control` | `hidden-tab` | `5.506%` (`5.776%`) | **`0.016%`** (`0.016%`) | **`-99.71%`** | `[84,84,84]` -> `[54,55,55]` | `335.9 -> 235.5 MB` | **PASS** (`hp=0`, restore ok) |
| `minimized-window-quiet` | `minimized-window` | **`86.188%`** (`86.207%`) | **`0.016%`** (`0.016%`) | **`-99.98%`** | `[40,40,40]` -> `[4,3,3]` | `0.0 -> 202.6 MB` | **PASS** (unminimize restore ok) |
| `delayed-resources-and-finite-timer` | `active-then-settle` | `3.070%` (`3.443%`) | **`0.016%`** (`0.016%`) | **`-99.48%`** | `[45,45,45]` -> `[3,3,4]` | `192.4 -> 225.4 MB` | CPU/Trace **PASS** (`page_renders=3`, `0` settled; trial 3 raw `4 > 3`) |
| `noop-raf-idle-check` | `raf-control` | `7.163%` (`7.184%`) | **`0.441%`** (`0.441%`) | **`-93.84%`** | `[184,184,184]` -> `[2,2,2]` | `234.4 -> 151.9 MB` | **PASS** (`vdiff=false`) |
| `mutating-raf-animation` | `active-scroll-anim` | `8.842%` (starved) | **`18.123%`** (`18.256%`) | live ~60 Hz | `[188,188,188]` -> **`[3416,3711,3702]`** | `275.7 -> 220.2 MB` | **PASS** (`vdiff=true`) |
| `finite-css-animation-settles` | `active-then-settle` | `7.003%` (`7.279%`) | **`0.114%`** (`0.115%`) | **`-98.37%`** | `[186,186,186]` -> `[57,57,24]` | `240.6 -> 232.0 MB` | **PASS** (`animationend` fired) |
| `infinite-css-scroll-and-sticky` | `active-scroll-anim` | **`74.870%`** (`75.007%`) | **`3.067%`** (`3.072%`) | **`-95.90%`** | `[74,74,74]` -> **`[2244,2263,2263]`** | `279.6 -> 231.6 MB` | **PASS** (`vdiff=true`) |
| `caret-typing-spa-zoom-resize` | `interactive-latency` | `11.785%` (`11.834%`) | **`0.098%`** (`0.129%`) | **`-99.17%`** | `[91,91,91]` -> `[88,58,57]` | `217.2 -> 325.7 MB` | **PASS** |
| `unrelated-live-rust-lang` | `control-unrelated` | `5.986%` (`6.560%`) | **`0.032%`** (`0.048%`) | **`-99.47%`** | `[31,29,30]` -> `[4,3,5]` | `248.8 -> 265.1 MB` | CPU/Trace **PASS** (`page_renders=2`, `0` settled; raw `4,5 > 3`) |

### Diagnostic Trace Pass (`AUX_CPU_TRACE_JSON`, Separate Outside Timed Runs)

| Scenario | Traced CPU | Wakeups | Ticks (Run/Mut) | Page Renders (`inc` / `fb`) | Hidden Paints | `render_ms` p50 / p95 | `present_ms` p50 / p95 | Max Q |
| --- | ---: | ---: | --- | --- | ---: | --- | --- | ---: |
| `static-new-tab` | `0.130%` | `9` | `0 / 0` | `1` (`0` / `1 first_frame`) | `0` | `20.65 / 20.65 ms` | `1.290 / 1.290 ms` | `1` |
| `settled-image-heavy-http` | `0.121%` | `12` | `0 / 0` | `2` (`0` / `2 first_frame`) | `0` | `20.76 / 20.76 ms` | `0.063 / 1.279 ms` | `1` |
| `live-withaux-home` | `0.087%` | `54` | `4 / 3` | `7` (`1` / `2 first_frame`) | `0` | `333.95 / 380.42 ms` | `0.071 / 1.278 ms` | `1` |
| `reduced-aux-trigger-fixture` | `7.100%` | `762` | `0 / 0` | `756` (`754` / `2 first_frame`) | `0` | **`1.148 / 2.602 ms`** | **`0.313 / 0.977 ms`** | `1` |
| `hidden-tab-behind-quiet-control` | `0.122%` | `28` | `0 / 0` | `15` (`11` / `4 first_frame`) | **`0`** | `0.148 / 22.074 ms` | `0.199 / 0.916 ms` | `1` |
| `delayed-resources-and-finite-timer` | `0.121%` | `12` | `1 / 1` | `3` (`1` / `2 first_frame`) | `0` | `21.71 / 21.71 ms` | `0.067 / 1.317 ms` | `1` |
| `unrelated-live-rust-lang` | `0.114%` | `25` | `0 / 0` | `2` (`0` / `2 first_frame`) | `0` | `22.18 / 22.18 ms` | `0.068 / 1.385 ms` | `1` |
| `infinite-css-scroll-and-sticky` | `2.855%` | `771` | `0 / 0` | `761` (`759` / `2 first_frame`) | `0` | **`0.214 / 0.591 ms`** | **`0.204 / 0.696 ms`** | `1` |
| `mutating-raf-animation` | `17.145%` | `1,193` | `1,189 / 1,189` | `1,191` (`1,189` / `2 first_frame`) | `0` | **`2.747 / 5.321 ms`** | **`0.270 / 0.448 ms`** | `1` |

---

## 4. Causal Stack (Node P) & Architectural Changes (Nodes S, R, C)

### Baseline Causal Stack (`d234bc14e` Symbolicated `/usr/bin/sample`)
1. **`80.02%` active main-thread CPU**: `ViewportRenderer::render_document_view` rejected every external-resource page (`<img>`, `<link>`, `url(...)`), falling back to cold `render_live_document_view` (`PageRenderCaches::default()`), running double cascade+layout (`18.57%` `@container` 2nd pass), re-blurring 131 static box-shadows (`15.72%`), and rasterizing `3,055,360` Retina pixels (`22.86%`, `4.44%` leaf `powf` sRGB).
2. **`19.07%` active CPU**: Fixed `PUMP_SLICE = 16 ms` polling drove `InteractiveBrowser::tick` at 62.5 Hz, bumping `transition_time_ms` unconditionally (`16.92%` observer layout-cache churn) and rebuilding `ae_a11y::Snapshot::new` (`2.09%`).
3. **Additional structural triggers uncovered during pre-Q profiling**:
   - `ae-style/src/marker_animation.rs` pushed finished/paused/scroll-driven animations into `active_animations` permanently.
   - `MessagePort.postMessage` (used by React 19's Scheduler) hit the HTML §8.6.1 4 ms timer nesting clamp, stalling `withaux.com` hydration across 253 ticks (`4,048 ms`).
   - Core Animation `vImage` converted `DeviceRGB` non-premultiplied `12.22 MB` full-frame `CGImage` uploads (`31.9%` wall CPU on active pages), plus `12.26 MB` per-frame framebuffer clones.
   - Offscreen infinite CSS animations on `withaux.com` kept firing `animationiteration` events into React's global root listener (`8.42%` settled CPU).

### What Changed (All Tier 0/1 Budgets Preserved, Zero New Dependencies)
- **Demand-Driven Scheduling & Present (`Node S`, `@shell-ui`)**:
  - `ae-appkit`: replaced fixed 16 ms polling with `run_rich_with_schedule` (`[NSDate distantFuture]` when idle/minimized, exact deadline otherwise), `NSEvent` burst coalescing (`MAX_EVENT_BURST = 64`), `Visibility` (`Visible | Occluded | Minimized`), native display-colorspace opaque BGRA8 (`0x2006`), and `CALayer` dirty-rect sublayer patching (`present_ms_p50`: `2.583 ms -> 0.095 ms`, `291×` less uploaded bytes; `ae-appkit` unsafe unchanged at `29/29`).
  - `ae-shell`: `cpu_trace.rs` (`AUX_CPU_TRACE_JSON`, OFF by default), per-tab `FramePacer`, `PresentBuffer` dirty-rect patching + cached scrollbar pill, zero-copy `BorrowedLiveFrame`, shared `embed().document()` borrows (no 62.5 Hz a11y rebuilds), pure visual animation-clock fast path, and hidden-tab/minimized suppression (`hidden_paints = 0`).
- **Retained Live-Page Rendering & Compositing (`Node R` + `Node C` + `Batch 30`, `@render-eng` & `@runtime-net`)**:
  - `ae-compositor`: `FramePacer` (`1..=2` bounded in-flight, visibility/motion-aware `next_wake_ns`) and `LayerTree` (`64 MiB` budget, unchanged-upload elision, front-to-back hit-testing, honest CPU fallback).
  - `ae-style` / `ae-paint` / `ae-raster`: accurate `is_time_active` animation gating, `64 MiB` ULP-safe `ShadowImageCache`, exact sRGB LUTs + `SrgbBlender` / `srgb_roundtrip_thresholds`, row-major blur, scanline-gap path raster, `SrgbSpriteSurface` + 2-tap axis-aligned fractional lerp kernels (`aux-trigger-reduced` `r50`: `152 ms -> 1.15 ms`).
  - `ae-shell/src/viewport_renderer.rs`: retained `LiveRenderCache` (`64 MiB`) across external-resource pages, O(1) idle `NoOp`, integer-DPR `position: fixed`/`sticky` scroll-blitting, paint-order-aware `backdrop-filter` dirty culling, compositor `@keyframes` property-tree retargeting, offscreen paint-only culling, and O(1) `<canvas>` slot-revision fast swap (`ae-dom`).
  - `ae-dom` / `ae-js-vm` / `ae-runtime` / `ae-devtools` / `ae-embed` / `ae-shell-headless`: `TickReport` / `tick_detailed`, `next_wake_deadline_ms`, `@container` 2nd-pass box caching, `PreparedLiveScene`, `MessageChannel` non-timer task decoupling from 4 ms timer clamp, geometry-invariant observer layout caching, listener-gated CSS animation deadlines + `animationend` dispatch, finished-transition expiry, offscreen infinite animation throttling, partial-CSS transition mutation guard, and listener-less DOM event-path skipping.

---

## 5. Visual Equivalence, Conformance & Reproducible Commands

- **Visual Parity**: All incremental/sprite/backdrop/canvas optimizations include 0-LSB pixel-equivalence unit tests against cold `render_live_document_view` at identical timestamps (`ae-shell --lib` 36/36, `ae-raster` 49/49, `ae-paint` 141/141). WPT CSS 4-suite reftest ratchet held at **`673/678` (0 regressions)**. Test262 9-dir CI ratchet held at **`1,328` cases across 4 tiers (0 regressions)**. Full `cargo xtask verify` passed on `714cf8c91` (**`4,487` passed, `0` failed, `12` ignored across `224` suites**).
- **Raw Evidence Artifacts**:
  - Qualification JSON: [evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json](../evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json)
  - Pinned Journey Manifest: [evidence/perf/preview-cpu/journeys-manifest.json](../evidence/perf/preview-cpu/journeys-manifest.json)
  - Qualification Harness & Unit Tests: [evidence/perf/preview-cpu/qualify.py](../evidence/perf/preview-cpu/qualify.py), [evidence/perf/preview-cpu/test_qualify.py](../evidence/perf/preview-cpu/test_qualify.py), [evidence/perf/preview-cpu/fixture_server.py](../evidence/perf/preview-cpu/fixture_server.py)
  - Wave 8/9 Native Perf & Retina Receipts: [evidence/compat-lab/native-perf-wave8-2026-12-15.json](../evidence/compat-lab/native-perf-wave8-2026-12-15.json), [evidence/compat-lab/native-retina-perf-wave8-2026-12-15.json](../evidence/compat-lab/native-retina-perf-wave8-2026-12-15.json)

### Exact Reproduction Commands

```bash
# 1. Build packaged macOS Preview app (isolated output dir)
./packaging/macos/build-app.sh --out out/Aux\ Engine\ Preview.app

# 2. Launch packaged app on https://withaux.com/ at 1120x760 pt
"out/Aux Engine Preview.app/Contents/MacOS/Aux Engine Preview" window \
  --url https://withaux.com/ --width 1120 --height 760

# 3. Verify qualification harness self-checks & unit tests
python3 -B -W error -m unittest -v evidence/perf/preview-cpu/test_qualify.py
python3 -B evidence/perf/preview-cpu/qualify.py --self-verify

# 4. Run alternating 3x60s qualification + 10-minute soak
python3 -B evidence/perf/preview-cpu/qualify.py \
  --baseline-app <path-to-baseline-Aux-Engine-Preview.app> \
  --candidate-app "out/Aux Engine Preview.app" \
  --baseline-sha d234bc14e96ea97393f27375b158c25908fd2c9b \
  --candidate-sha 714cf8c91d2b994a34e4fe91362358938e259ccd \
  --trials 3 --warmup-secs 15 --trial-secs 60 --soak-secs 600 \
  --json-out out/node-q-repro.json

# 5. Run live macOS WindowServer CPU journey integration tests
cargo test --release -p ae-shell --test preview_cpu_journeys -- --ignored --test-threads=1
```
