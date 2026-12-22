# Aux Engine — Public Research Preview Compatibility Matrix

> **Dated record.** This page describes the December 15, 2026 preview and is no longer updated. For current test counts and results, read [STATUS.md](STATUS.md); for current program order and packet state, read [roadmap/README.md](roadmap/README.md). Since this page was written, import maps have landed, the unsafe ledger has moved from 185 to 215 audited lines, and the sandboxed renderer has taken over page state, input and drawing for the preview window (note: frame counts in this dated matrix include frames in other processes attached by the driver, not only the page itself). Later 100-site runs measured 80 meaningful and 68 recognizable desktop pages (Moonshot 02), then 72 and 63 (Moonshot 05).

> **Status**: Final Wave 5 Public Research Preview (`main` @ `b87ca40f3` / engine verified on `6bcfca25e`, `2026-12-15`).
>
> Policy: Only directly measured results from pinned corpora, `cargo xtask verify`, and `evidence/compat-lab/` reports are recorded here. Reference oracle: Chrome for Testing `160.0.8195.7`.

## 1. Conformance & Engine Gate Summary

| Suite / Gate | Verified status on 2026-12-15 | Source / Provenance |
| --- | --- | --- |
| Workspace verification (`cargo xtask verify`) | **4,260 passed, 0 failed, 8 ignored** (`220` suites); `0` unsafe-ledger violations (`45` Tier 0 crates at `0/0`, `10` Tier 1/2 at `185` total); `0` oxlint errors/warnings (`37` repo files) | `main` @ `6bcfca25e`, [RESEARCH-PREVIEW-STATUS.md](RESEARCH-PREVIEW-STATUS.md) |
| WPT CSS Reftests (`wpt_reftest_runner`) | **673 / 678 passed** (`672` pixel-identical, `4` failed, `1` skipped): `css-color` 318/321, `css-display` 224/226, `css-nesting` 17/17, `css-shadow` 114/114 | [evidence/reftests/](../evidence/reftests/), `reftest_ratchet.py` (`ebfa52c4e`) |
| Test262 (Tier 0 Interpreter) | **52,336 / 52,336 passed** (`100.000%` of runnable pinned corpus; excludes 1,495 staging and 286 fixtures) | Pinned revision `380d42b73e4b`, [STATUS.md](STATUS.md#full-test262-run) |
| Test262 Native JIT (9-directory CI subset) | **1,050 / 1,328** distinct native cases (`1,328 / 1,328` Tier 0; Tier 1: `377`, Tier 2: `1,050`, Tier 3: `863`); full-corpus native **TBD** | [evidence/](../evidence/) `test262-*-all.json`, [STATUS.md](STATUS.md#javascript-call-optimization) |
| Chromium Differential Fixture Smoke (`pnpm compat`) | `controls/*` **3 / 3** (`blank`, `match`, `script-error`); `pages/cart` `match`, `pages/article` `pixel-difference` | Baseline `47e5ce484`; Phase 6 confirmed `cart` & `gallery` match (`dashboard` `1070px` subpixel, `article` font rasterization) |
| Headless Perf & Memory (`perf_lab --enforce`) | Cold start **26.06 ms** (budget `150 ms`), spare assign **0.14 ms** (budget `5 ms`), **0** dropped frames at `60 / 120 / 240 Hz`, `16,693.4 ops/s` | Local Apple Silicon release run on `939903636`; GH `Perf Lab` `49523009760` 3/3 green on `aec08e091` |
| Live Memory & Latency vs Chrome Tree (`perf-rss-wave5`) | `local-article` **70.6 MB** (`10.0%`, **198 ms**), `live-example-com` **74.6 MB** (`10.7%`, **558 ms**), `live-withaux-com` **379.9 MB** (`52.1%` of Chrome `728.7 MB`, **12,469 ms** warm); `500-op` stress `450/450` (`3,846 ops/s`) + `50/50`, `0` crashes | [perf-rss-wave5-2026-12-15.json](../evidence/compat-lab/perf-rss-wave5-2026-12-15.json) |
| Independent Security & Architecture Audit (`@verifier`) | **Approved for Public Research Preview** (`47e5ce484..6bcfca25e`); Seatbelt `ae-renderer` `EPERM`/`EACCES` + `8/8` replay; external red-team **TBD** | `6bcfca25e`, [RELEASE-NOTES-PREVIEW.md](RELEASE-NOTES-PREVIEW.md#security--architecture-audit-summary) |

---

## 2. Baseline-to-Wave-5 100-Site Progression

Measured against Chrome for Testing `160.0.8195.7` (`1280×800` desktop, `390×844` narrow) with all `100` sites retained in the denominator:

| Run | Report | Meaningful (Desktop) | Recognizable (Desktop) | Priority Meaningful / Recognizable | Mean Fidelity (Desktop) | Interaction-Ready (`0` err) | Timeouts | Crashes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial 100 | [baseline-100-2026-12-15.json](../evidence/compat-lab/baseline-100-2026-12-15.json) | 45 / 100 | 7 / 100 | 10 / 0 | 22.3 | — | 29 | 0 |
| Clean 100 Baseline | [baseline-100-clean-2026-12-15.json](../evidence/compat-lab/baseline-100-clean-2026-12-15.json) | 53 / 100 | 22 / 100 | 12 / 3 | 34.0 | 15 / 100 | 14 | 0 |
| Wave 3 100-Site | [wave3-100-2026-12-15.json](../evidence/compat-lab/wave3-100-2026-12-15.json) | 63 / 100 | 40 / 100 | 13 / 8 | 41.8 | **43 / 100** | 13 | 0 |
| Wave 4 100-Site | [wave4-100-2026-12-15.json](../evidence/compat-lab/wave4-100-2026-12-15.json) | **68 / 100** | 42 / 100 | **15** / **10** | 44.6 | 40 / 100 | **5** | 0 |
| **Wave 5 100-Site** | [wave5-100-2026-12-15.json](../evidence/compat-lab/wave5-100-2026-12-15.json) | 66 / 100 | **43 / 100** | 14 / **10** | **45.5** | 26 / 100 *(note 1)* | 7 | **0** |

> *(1) Note on `Interaction-Ready`:* In Wave 5, executing `<script type="module">` instead of skipping module scripts (`runtime-net` 2C) uncovered real unmapped bare module specifiers (`<script type="importmap">`) and module hydration fuel limits on sites that previously passed silently, lowering zero-error meaningful renders from `40/100` (Wave 4) / `43/100` (Wave 3) to `26/100` while boosting layout fidelity (`45.5`) and `recognizably-correct` (`43/100`, `+21` over baseline).

---

## 3. Priority-20 Real-World Websites (`wave5-100-2026-12-15.json`)

- **Priority Meaningful Renders**: **14 / 20** desktop (`+2` vs clean baseline `12/20`; peaked `15/20` in Wave 4)
- **Priority Recognizably Correct**: **10 / 20** desktop (`+7` vs clean baseline `3/20`)
- **Priority Headlessly Interaction-Ready**: **7 / 20** desktop (`11/20` in Wave 4)
- **Browser crashes**: **0**

| # | Site | Desktop Meaningful | Desktop Recognizable | Desktop Score | Narrow Score | Overall Status & Primary Diagnostic Cluster |
| ---: | --- | --- | --- | ---: | ---: | --- |
| 1 | `https://withaux.com` | Yes | Yes | 69.7 | 60.8 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 2 | `https://google.com` | Yes | No | 29.6 | 31.6 | `meaningful-degraded` (`js-runtime-errors-degraded`) |
| 3 | `https://wikipedia.org` | Yes | Yes | 59.5 | 56.4 | `meaningful-degraded` (`healthy-or-minor-diff`) |
| 4 | `https://en.wikipedia.org/wiki/Web_browser` | Yes | No | 47.7 | 57.7 | `meaningful-degraded` (`layout-visual-divergence`) |
| 5 | `https://news.ycombinator.com` | Yes | Yes | 71.4 | 53.0 | `meaningful-degraded` (`healthy-or-minor-diff`) |
| 6 | `https://github.com` | Yes | No | 65.4 | 59.9 | `meaningful-degraded` (`js-runtime-errors-degraded` — missing `importmap` bare specifier) |
| 7 | `https://github.com/rust-lang/rust` | Yes | Yes | 66.7 | 75.3 | `recognizably-correct` (`js-runtime-errors-degraded` — missing `importmap` bare specifier) |
| 8 | `https://reddit.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`blank-or-collapsed-layout`) |
| 9 | `https://youtube.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`blank-or-collapsed-layout`; `0` script errors) |
| 10 | `https://apple.com` | Yes | Yes | 69.8 | 62.8 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 11 | `https://stripe.com` | Yes | Yes | 63.2 | 68.6 | `recognizably-correct` (`svg-unsupported-elements`: `49 -> 1`) |
| 12 | `https://linear.app` | Yes | No | 73.0 | 65.6 | `meaningful-degraded` (`healthy-or-minor-diff`, SSIM `0.804`) |
| 13 | `https://vercel.com` | Yes | Yes | 64.2 | 67.7 | `recognizably-correct` (`svg-unsupported-elements`) |
| 14 | `https://tailwindcss.com` | No | No | 24.0 | 41.6 | `non-meaningful-png` (`blank-or-collapsed-layout` — module hydration fuel limit; `71.2` in Wave 4) |
| 15 | `https://react.dev` | Yes | Yes | 69.7 | 64.0 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 16 | `https://developer.mozilla.org` | Yes | Yes | 60.6 | 57.3 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 17 | `https://openai.com` | No | No | 0.0 | 15.9 | `challenge-blocked` (`bot-challenge-or-auth-wall`; `0/128` JS errors when unblocked) |
| 18 | `https://notion.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`js-execution-failure-empty-dom`) |
| 19 | `https://figma.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`blank-or-collapsed-layout`) |
| 20 | `https://rust-lang.org` | Yes | Yes | 75.6 | 72.9 | `recognizably-correct` (`healthy-or-minor-diff`, SSIM `0.671`) |

---

## 4. 100-Site Pinned Corpus by Category (`wave5-100-2026-12-15.json`)

Full 100-site Wave 5 run (`concurrency=2`, 45s timeout, Chrome oracle `160.0.8195.7`):
- **Meaningful renders**: **66 / 100** desktop (**70 / 100** narrow, **65 / 100** both, `81/100` desktop PNGs, `83/100` narrow)
- **Recognizably correct layouts**: **43 / 100** desktop (**41 / 100** narrow, **36 / 100** both)
- **Headlessly interaction-ready (`--probe-interactions`, 0 script/resource errors)**: **26 / 100** desktop
- **Mean visual fidelity**: **45.5** desktop / **44.7** narrow | **Crashes**: **0** | **Timeouts**: **7** (`87` Chrome-reachable, `12` challenge/auth walls)

| Category | Sites | Meaningful (Desktop) | Recognizably Correct (Desktop) | Headlessly Interactive (Desktop) |
| --- | ---: | ---: | ---: | ---: |
| `docs` | 8 | 8 / 8 | 6 / 8 | 5 / 8 |
| `responsive` | 4 | 4 / 4 | 4 / 4 | 0 / 4 |
| `framework` | 7 | 6 / 7 | 4 / 7 | 4 / 7 |
| `static` | 6 | 4 / 6 | 4 / 6 | 3 / 6 |
| `priority` | 20 | 14 / 20 | 10 / 20 | 7 / 20 |
| `search` | 5 | 5 / 5 | 3 / 5 | 2 / 5 |
| `news` | 7 | 4 / 7 | 3 / 7 | 1 / 7 |
| `typography-heavy` | 6 | 5 / 6 | 2 / 6 | 0 / 6 |
| `saas` | 8 | 4 / 8 | 2 / 8 | 0 / 8 |
| `multilingual` | 4 | 4 / 4 | 1 / 4 | 2 / 4 |
| `forms` | 4 | 1 / 4 | 1 / 4 | 1 / 4 |
| `image-heavy` | 5 | 2 / 5 | 1 / 5 | 1 / 5 |
| `animations` | 4 | 2 / 4 | 1 / 4 | 0 / 4 |
| `svg-heavy` | 5 | 1 / 5 | 1 / 5 | 0 / 5 |
| `e-commerce` | 7 | 2 / 7 | 0 / 7 | 0 / 7 |

---

## 5. Interaction, Application & Open Target Gaps

| Surface / Capability | Status | Evidence / Notes |
| --- | --- | --- |
| Local interaction fixtures (`interaction-fixtures-wave5-2026-12-15.json`) | **5 / 5** Chrome CDP journeys; **5 / 5** Aux initial renders (`0` script errors, SSIM `0.8936–0.9735`); **5 / 5** Aux `--probe-interactions` | Covers `forms`, `links`, `focus`, `scroll`, `spa-state` with `post_interaction_errors=0` (`412–1540 ms`) |
| Multi-process OOPIF replay (`ae-shell replay`) | **8 / 8** canonical steps (site isolation, input, selection, OOPIF a11y, BFCache, crash recovery) | `65.6 ms` startup, `80 us` spare assign, `120 Hz` `0` missed deadlines in `perf-rss-wave5` |
| Native macOS shell (`Aux Engine Preview.app`) | **Verified RC** on Apple Silicon (`arm64`): Retina 2x chrome + native 2x Retina page `device_scale`, `NSMenu`, tabs, NTP, Find, Zoom, clipboard, `SharedSubresourceCache` | `58/58` tests, `239.6–242.1 MB` RSS, `120 Hz` `0` missed deadlines; `Aux-Engine-Preview.dmg` (`15M`, `hdiutil verify` VALID), `aux-engine-preview-demo.mp4` (`3.7M`), `12` PNGs |
| Native Linux window | **Not shipped** | Wayland adapter supports replay/surface plumbing only |

### Open Post-Preview Acceptance Gaps (vs Aspirational Targets)
- **100-site targets**: Meaningful (`66/100`, peak `68/100` vs `95/100`), Recognizable (`43/100` vs `85/100`), Live interactions (`26/100` zero-error meaningful, peak `43/100` + `5/5` probes vs `75/100`), and Strong priority (`>=80`) sites (`0/20`) remain open.
- **Soak testing**: 500-op stress (`450/450` serve + `50/50` nav) and `ae-shell reliability_stress` pass; a full 2-hour continuous endurance soak has not yet run (**TBD**).
- **Primary web-platform root causes**: `<script type="importmap">` bare specifier mapping (`github.com`), module hydration fuel exhaustion (`tailwindcss.com`), SPA blanking (`vite.dev`/`lucide.dev`/`youtube.com`/`reddit.com`), and full in-sandbox `ae-renderer` execution for live pages.

---

## 6. Engine Subsystem Readiness

| Subsystem | Supported / Strong | Known Preview Gaps |
| --- | --- | --- |
| HTML & URLs | HTML5 parser + html5lib suites (`ae-html`), presentational hints (`ae-style`), RFC 3986/WHATWG URL (`ae-url`), RFC 2397 `data:` URLs, `Document.importNode`, `CDATASection`, encodings (`ae-encoding`) | Legacy quirks/edge cases remain tracked against full WPT |
| CSS & Layout | Cascade/selectors/nesting, `Arc` CoW custom properties, `LayoutCache` memoization, flexbox, grid (`fr` tracks), `aspect-ratio` cross-axis transfer, block/inline/floats/tables, `@keyframes` & `scroll()` timelines, `clip-path: inset(...)`, gradient + `url()` `mask-image`, stylesheet-base `url(...)`, `-webkit-backdrop-filter` | Remaining 4 WPT reftest failures; complex SPA collapsed layouts (`reddit.com`, `figma.com`) |
| Text & Fonts | Core Text discovery (`ae-text`), Unicode shaping/bidi, `@font-face` TTF/OTF/WOFF1/WOFF2 + `face_index`, system fallbacks | Subpixel/hinting polish on edge font subsets |
| Paint & Raster | Clean-room CPU raster (`ae-raster`), `BackdropFilter`, rounded clip layers, radial/conic/Oklab gradients, `background-clip: text`, multi-layer backgrounds, `box-shadow`, inline SVG vector lowering + SVG presentation attributes + `currentcolor` + `var()` + `.svg` `<img>` rasterization, PNG/JPEG/GIF/WebP | Remaining SVG `<mask>`/`clipPath` edge cases |
| JavaScript & DOM | Tier 0 ES2024+ interpreter (`52,336/52,336` Test262), Tier 1–3 JIT (`ae-jit`/`ae-codegen`), generational compacting GC (`ae-gc`) with callback/module safepoint roots, `XMLHttpRequest`, `<script type="module">`/dynamic `import()`, `Canvas2D`, `Window`/`MediaQueryList`/selectors, `WebStorage`, `document.cookie`, `MessageChannel`/`MessagePort`, `atob`/`btoa`, `PromiseRejectionEvent`, `PerformanceTiming`, pinned React 19 / Vue 3 / Svelte 5 integration | Full-corpus JIT coverage, `<script type="importmap">`, module hydration fuel budgets, JS parser/runtime edge cases |
| Networking & Security | `ae-net` HTTP/1.1 + clean-room HTTP/2 + TLS (`rustls`), `SharedSubresourceCache`, `44/54` Tier 0 `ae-*` crates (+ `xtask`), `ae-sandbox` macOS Seatbelt / Linux `prctl`, independent security audit (`6bcfca25e`) **approved for Research Preview** | Live `ae-shell` page DOM/JS/raster runs in host process alongside `ae-renderer` IPC; Linux seccomp/Landlock staged; external red-team audit **TBD** |
