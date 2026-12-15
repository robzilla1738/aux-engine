# Aux Engine — Public Research Preview Compatibility Matrix

> **Status**: Interim Wave 2 snapshot (`main` @ `5609ce7a9`, `2026-12-15`). Final Wave 3 100-site and interaction-probe numbers are marked **TBD** until the end-of-mission sweep completes.
>
> Policy: Only directly measured results from pinned corpora, `cargo xtask verify`, and `evidence/compat-lab/` reports are recorded here. Reference oracle: Chrome for Testing `160.0.8195.7`.

## 1. Conformance & Engine Gate Summary

| Suite / Gate | Current Verified Status | Source / Provenance |
| --- | --- | --- |
| Workspace verification (`cargo xtask verify`) | **4,211 passed, 0 failed, 8 ignored** (`219` suites); `0` unsafe-ledger violations; `0` oxlint errors/warnings | `main` @ `5609ce7a9`, [RESEARCH-PREVIEW-STATUS.md](RESEARCH-PREVIEW-STATUS.md) |
| WPT CSS Reftests (`wpt_reftest_runner`) | **673 / 678 passed** (`672` pixel-identical, `4` failed, `1` skipped): `css-color` 318/321, `css-display` 224/226, `css-nesting` 17/17, `css-shadow` 114/114 | [evidence/reftests/](../evidence/reftests/), `reftest_ratchet.py` (`95c0c13d1`) |
| Test262 (Tier 0 Interpreter) | **52,336 / 52,336 passed** (`100.000%` of runnable pinned corpus; excludes 1,495 staging and 286 fixtures) | Pinned revision `380d42b73e4b`, [STATUS.md](STATUS.md#full-test262-run) |
| Test262 Native JIT (9-directory CI subset) | **1,050 / 1,328** distinct native cases (`1,328 / 1,328` Tier 0; Tier 1: `377`, Tier 2: `1,050`, Tier 3: `863`); full-corpus native **TBD** | [evidence/](../evidence/) `test262-*-all.json`, [STATUS.md](STATUS.md#javascript-call-optimization) |
| Chromium Differential Fixture Smoke (`pnpm compat`) | `controls/*` **3 / 3** (`blank`, `match`, `script-error`); `pages/cart` `match`, `pages/article` `pixel-difference` | Verified baseline `47e5ce484`; `pages/dashboard` hit 30s Chrome timeout during baseline run |
| Headless Perf & Memory (`perf_lab --enforce`) | Cold start **26.06 ms** (budget `150 ms`), spare assign **0.14 ms** (budget `5 ms`), **0** dropped frames at `60 / 120 / 240 Hz`, `16,693.4 ops/s` | Local Apple Silicon release run on `939903636`; GH `Perf Lab` `49494945265` 3/3 green |
| Live Memory vs Chrome Tree (`perf-rss-wave2`) | `local-article` **70.3 MB** (`10.1%`), `live-example-com` **74.0 MB** (`10.6%`), `live-withaux-com` **367.1 MB** (`50.5%` of Chrome `726.5 MB`) | [perf-rss-wave2-2026-12-15.json](../evidence/compat-lab/perf-rss-wave2-2026-12-15.json) |
| Miri Strict Provenance (`CI`) | **Pass** across `ae-base` (`4/4`), `ae-ipc-schema` (`4/4`), `ae-testing` (`117/117`), `xtask` (`5/5`) | GH Actions `CI` (`49484664139`, `49494945054`) |

---

## 2. Priority-20 Real-World Websites (`wave2-priority-20-2026-12-15.json`)

Measured against Chrome for Testing `160.0.8195.7` at Desktop (`1280×800`) and Narrow (`390×844`):
- **Meaningful renders**: **13 / 20** desktop, **13 / 20** narrow, **13 / 20** both (`0` crashes, `3` timeouts)
- **Recognizably correct layouts**: **5 / 20** desktop, **6 / 20** narrow, **4 / 20** both (Wave 3 target re-sweep pending `runtime-net` Increment 2A + `render-eng` Phase 3/4)
- **Headlessly interaction-ready** (meaningful render with 0 script/resource failures): **7 / 20** desktop
- **Mean visual fidelity**: **42.2** desktop / **41.2** narrow

| # | Site | Desktop Meaningful | Desktop Recognizable | Desktop Score | Narrow Score | Overall Status & Primary Diagnostic Cluster |
| ---: | --- | --- | --- | ---: | ---: | --- |
| 1 | `https://withaux.com` | Yes | Yes | 66.2 | 60.6 | `recognizably-correct` (`svg-unsupported-elements`; `0` script errors) |
| 2 | `https://google.com` | Yes | No | 28.3 | 30.8 | `meaningful-degraded` (`js-runtime-errors-degraded`) |
| 3 | `https://wikipedia.org` | Yes | No | 55.2 | 55.7 | `meaningful-degraded` (`js-runtime-errors-degraded`) |
| 4 | `https://en.wikipedia.org/wiki/Web_browser` | Yes | No | 59.3 | 54.6 | `meaningful-degraded` (`js-runtime-errors-degraded`) |
| 5 | `https://news.ycombinator.com` | Yes | No | 55.5 | 53.0 | `meaningful-degraded` (`healthy-or-minor-diff`) |
| 6 | `https://github.com` | Yes | No | 63.5 | 57.5 | `meaningful-degraded` (`svg-unsupported-elements`) |
| 7 | `https://github.com/rust-lang/rust` | No | No | 0.0 | 0.0 | `failed` (`engine-timeout`) |
| 8 | `https://reddit.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`blank-or-collapsed-layout`) |
| 9 | `https://youtube.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`js-execution-failure-empty-dom`) |
| 10 | `https://apple.com` | Yes | Yes | 70.0 | 61.1 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 11 | `https://stripe.com` | Yes | No *(Yes narrow)* | 52.3 | 68.0 | `meaningful-degraded` (`svg-unsupported-elements`) |
| 12 | `https://linear.app` | Yes | No | 51.7 | 51.1 | `meaningful-degraded` (`svg-unsupported-elements`) |
| 13 | `https://vercel.com` | Yes | Yes | 58.6 | 64.1 | `recognizably-correct` (`js-runtime-errors-degraded`) |
| 14 | `https://tailwindcss.com` | Yes | Yes | 71.1 | 58.2 | `meaningful-degraded` (`js-runtime-errors-degraded`) |
| 15 | `https://react.dev` | No | No | 0.0 | 0.0 | `failed` (`engine-timeout`) |
| 16 | `https://developer.mozilla.org` | Yes | Yes | 60.0 | 57.3 | `recognizably-correct` (`svg-unsupported-elements`) |
| 17 | `https://openai.com` | No | No | 24.0 | 17.4 | `challenge-blocked` (`bot-challenge-or-auth-wall`) |
| 18 | `https://notion.com` | No | No | 0.0 | 0.0 | `failed` (`engine-timeout`) |
| 19 | `https://figma.com` | No | No | 24.0 | 24.0 | `non-meaningful-png` (`blank-or-collapsed-layout`) |
| 20 | `https://rust-lang.org` | Yes | No *(Yes narrow)* | 56.0 | 62.8 | `meaningful-degraded` (`layout-visual-divergence`) |

---

## 3. 100-Site Pinned Corpus by Category (`baseline-100-clean-2026-12-15.json`)

> Note: The 100-site sweep below was captured on clean light-mode Chrome oracle baseline (`7cffa0aed`). A full 100-site Wave 3 re-sweep after all Phase 2/3/4 runtime and layout fixes is **TBD**.

Overall clean baseline: **53 / 100** meaningful desktop (**57 / 100** narrow, **49 / 100** both), **22 / 100** recognizably correct desktop (**28 / 100** narrow, **16 / 100** both), **15 / 100** headlessly interaction-ready, **0** browser crashes (`87` Chrome-reachable, `12` challenge/auth walls, `14` timeouts).

| Category | Sites | Meaningful (Desktop) | Recognizably Correct (Desktop) |
| --- | ---: | ---: | ---: |
| `docs` | 8 | 8 / 8 | 5 / 8 |
| `static` | 6 | 4 / 6 | 4 / 6 |
| `responsive` | 4 | 3 / 4 | 2 / 4 |
| `framework` | 7 | 6 / 7 | 2 / 7 |
| `priority` | 20 | 12 / 20 | 3 / 20 |
| `typography-heavy` | 6 | 4 / 6 | 1 / 6 |
| `svg-heavy` | 5 | 2 / 5 | 1 / 5 |
| `forms` | 4 | 1 / 4 | 1 / 4 |
| `image-heavy` | 5 | 1 / 5 | 1 / 5 |
| `news` | 7 | 3 / 7 | 1 / 7 |
| `e-commerce` | 7 | 1 / 7 | 1 / 7 |
| `multilingual` | 4 | 4 / 4 | 0 / 4 |
| `search` | 5 | 2 / 5 | 0 / 5 |
| `saas` | 8 | 2 / 8 | 0 / 8 |
| `animations` | 4 | 0 / 4 | 0 / 4 |

---

## 4. Interaction & Application Matrix

| Surface / Capability | Status | Evidence / Notes |
| --- | --- | --- |
| Local interaction fixtures (`interaction-fixtures-baseline-2026-12-15.json`) | **5 / 5** Chrome CDP journeys; **5 / 5** Aux initial renders (`0` script errors, SSIM `0.893–0.951`) | Automated Aux click/input `--probe-interactions` re-run **TBD** |
| Multi-process OOPIF replay (`ae-shell replay`) | **8 / 8** canonical steps (site isolation, input, selection, OOPIF a11y, BFCache, crash recovery) | Verified in CI & workspace tests |
| Native macOS shell (`Aux Engine Preview.app`) | **Verified** on Apple Silicon (`arm64`): Retina 2x chrome, `NSMenu` bar, tabs, NTP, Find-in-Page, Zoom, clipboard, per-tab `SharedSubresourceCache`, `reliability_stress` (500+ ops + 3 OOPIF recoveries) | `57/57` `ae-appkit`+`ae-shell` tests (incl. 2/2 WindowServer `--ignored`), `185.5–188.1 MB` RSS, `120 Hz` 0 missed frames; page `device_scale` **TBD** (`runtime-net` 2A) |
| Native Linux window | **Not shipped** | Wayland adapter supports replay/surface plumbing only |

---

## 5. Engine Subsystem Readiness

| Subsystem | Supported / Strong | Known Preview Gaps |
| --- | --- | --- |
| HTML & URLs | HTML5 parser + html5lib suites (`ae-html`), RFC 3986/WHATWG URL (`ae-url`), encodings (`ae-encoding`) | Legacy quirks/edge cases remain tracked against full WPT |
| CSS & Layout | Cascade/selectors/nesting, custom properties (`Arc` CoW), flexbox, grid, block/inline/floats/tables, `@keyframes`, `mask-image` gradients, `@media`, container-type containment | `url(...)` stylesheet-relative base URL resolution fix in progress; remaining 4 WPT reftest failures |
| Text & Fonts | Core Text discovery (`ae-text`), Unicode shaping/bidi, `@font-face` TTF/OTF/WOFF2, system fallbacks | WOFF1 `@font-face` & `face_index` wiring in `ae-runtime` in progress |
| Paint & Raster | Clean-room CPU raster (`ae-raster`), `BackdropFilter`, rounded clip layers, radial/conic/Oklab gradients, `box-shadow`, SVG path primitive rasterizer (`ae-layout`/`ae-paint`), PNG/JPEG/GIF/WebP | Inline `<svg>` / `<img src="*.svg">` runtime wiring (`svg-unsupported-elements` cluster) in progress |
| JavaScript & DOM | Tier 0 ES2024+ interpreter (`52,336/52,336` Test262), Tier 1–3 JIT (`ae-jit`/`ae-codegen`), generational compacting GC (`ae-gc`), `Canvas2D`, `Window`/`MediaQueryList`/selectors | Full-corpus JIT coverage, some parser syntax edges, `XMLHttpRequest`, `localStorage`/`document.cookie`/`MessageChannel` wiring in progress |
| Networking & Security | `ae-net` HTTP/1.1 + clean-room HTTP/2 + TLS (`rustls`), `SharedSubresourceCache`, 44/54 Tier 0 `#![forbid(unsafe_code)]` crates, `ae-sandbox` macOS Seatbelt / Linux `prctl` | `data:` URLs in `NetLoader`, full multi-process broker sandbox hardening & external red-team audit (**TBD**) |
