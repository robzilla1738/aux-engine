# Aux Engine — Public Research Preview Status

> Live integration and release readiness dashboard for the **Aux Engine Public Research Preview** (`main` branch, `/Volumes/1TB/aux-engine`).
>
> Policy: Only directly verified measurements from `main` (or explicitly labeled interim/historical baselines) are recorded here. Any unmeasured or unmerged target is marked **TBD**.

## Current Baseline Snapshot

- **Branch**: `main`
- **Verified Commit**: `ae2ac00ce` (merged `ebfa52c4e` + `73614c9e0`, verifying)
- **Remote**: `https://github.com/robzilla1738/aux-engine.git` (`origin/main`)
- **Host**: macOS arm64 (`rustc 1.99.0`, `cargo-deny`, `node`, `pnpm 11.28.12`, `oxlint 1.95.0`)
- **Last Full `cargo xtask verify` on `main`**: **PASS** on `ae2ac00ce` (`4,244` passed, `0` failed, `8` ignored across `220` suites; `0` unsafe-ledger violations; `0` oxlint warnings/errors; `cargo-deny` clean); verifying merged `preview/render-eng-p7` (`ebfa52c4e`) + `preview/runtime-net-2c` (`73614c9e0`)

---

## Research Preview Metrics

| Metric | Current Verified Status (`main` @ `ebfa52c4e` + `73614c9e0` merged) | Notes & Provenance |
| --- | --- | --- |
| Meaningful website renders | **68 / 100** desktop, **72 / 100** narrow, **67 / 100** both (`wave4-100`); **15 / 20** priority desktop | Wave 4 100-site ([wave4-100-2026-12-15.json](../evidence/compat-lab/wave4-100-2026-12-15.json), on `95152b21e`): **68/100** meaningful desktop (`+15` vs `baseline-100-clean` `53/100`, `+5` vs Wave 3 `63/100`), **72/100** narrow, **67/100** both, `80/100` desktop PNGs (`82/100` narrow), **5** timeouts (down from `14` baseline / `13` Wave 3), `0` crashes (`83` Chrome-reachable, `12` challenge walls). |
| Recognizably correct layouts | **42 / 100** desktop, **44 / 100** narrow, **35 / 100** both (`wave4-100`); **10 / 20** priority desktop | Wave 4 100-site (`wave4-100-2026-12-15.json`): **42/100** recognizable desktop (**`+20`** vs `baseline-100-clean` `22/100`, `+2` vs Wave 3), **44/100** narrow, **35/100** both; **10/20** priority desktop; mean fidelity **44.6** desktop / **45.1** narrow (`+10.6` desktop vs baseline); [perf-rss-wave4-2026-12-15.json](../evidence/compat-lab/perf-rss-wave4-2026-12-15.json): `local-article` `195ms`/`70.6 MB` (`10.1%`), `live-example-com` `481ms`/`74.1 MB` (`10.5%`), **`live-withaux-com` `12.36s` warm** (`368.3 MB` = `50.2%` of Chrome `734.2 MB`). |
| Successful interaction journeys | **40 / 100** (`wave4-100`, `43/100` `wave3-100`) headlessly interactive; **5 / 5** local interaction fixtures (`--probe-interactions`); native journeys pass unit + replay | [interaction-fixtures-wave4-2026-12-15.json](../evidence/compat-lab/interaction-fixtures-wave4-2026-12-15.json): **5/5** Chrome CDP journeys, **5/5** Aux initial renders (`0` script errors, SSIM `0.8936–0.9735`), and **5/5** Aux `--probe-interactions` (`399–1216ms`). `wave4-100-2026-12-15.json`: **40/100** desktop headlessly interactive across `83` Chrome-reachable sites (recovered all 4 Wave 3 probe fuel aborts: `react.dev`, `nodejs.org`, `heroicons.com`, `bbc.com`). Headless 8-step `ae-shell replay` & `ae-shell` 10/10 interactive input tests pass. |
| Priority websites reviewed | **20 / 20** | Wave 4 (`wave4-100-2026-12-15.json`): **15/20** meaningful desktop, **10/20** recognizable desktop (`github.com/rust-lang/rust` `71.4`, `react.dev` `66.9`, `news.ycombinator.com` `62.3`, `withaux.com`, `apple.com`, `stripe.com`, `vercel.com`, `developer.mozilla.org`, etc.), **0** crashes. |
| Strong priority website results | **0 / 20** (`10 / 20` recognizable in `wave4-100`) | Priority recognizable desktop progressed `1` (`baseline-priority-20`) -> `3` (`baseline-100-clean`) -> `4` (`wave1`) -> `5` (`wave2`) -> `8` (`wave3-100`) -> **`10`** (`wave4-100`); 0 strong results yet. |
| CSS reftests | **673 / 678 passed** (`672` pixel-identical) | Verified by `@verifier` (`#70`) on `65cd9728a` (`reftest_ratchet.py`, 0 regressions) and baseline receipts in [evidence/reftests/](../evidence/reftests/): `css-color` 318/321 (317 exact, 2 fail, 1 skip), `css-display` 224/226 (224 exact, 2 fail), `css-nesting` 17/17, `css-shadow` 114/114. |
| Tier 0 Test262 | **52,336 / 52,336 passed** (`100.000%`) | Verified full runnable corpus at pinned revision `380d42b73e4b` ([STATUS.md](STATUS.md#full-test262-run)); excludes 1,495 staging and 286 fixtures; interpreter (Tier 0) only. |
| Native JS execution | **1,050 / 1,328** (9-dir CI subset); full corpus **TBD** | Verified 9-directory CI subset ([evidence/test262-*-all.json](../evidence/), [STATUS.md](STATUS.md#javascript-call-optimization)): Tier 0 1,328/1,328; distinct native cases 1,050/1,328 (Tier 1: 377, Tier 2: 1,050, Tier 3: 863; 179 divergent due to unavailable tiers). |
| Workspace tests | **4,244 passed, 0 failed, 8 ignored** (`220` suites) on `ae2ac00ce`; verifying merged `ebfa52c4e` + `73614c9e0` | Verified via `cargo xtask verify` on `ae2ac00ce` (macOS arm64). On `cf0c2c2a7`/`5609ce7a9`: `CI` **6/6 jobs green** (`49499170296`). On `aec08e091`: `Perf Lab` (`49523009760`) **3/3 jobs green**. Re-running `cargo xtask verify` after merging `preview/render-eng-p7` (`ebfa52c4e`) and `preview/runtime-net-2c` (`73614c9e0`, `4,254/220` pre-merge). |
| Browser crashes | **0** (local checks, Priority-20, 100-site Wave 4, & 500-op headless/shell stress) | 0 crashes across workspace tests, `pnpm compat`, Priority-20, Wave 4 100-site (`wave4-100-2026-12-15.json`), Wave 4 500-op headless stress (`450/450` serve @ `3,750 ops/s` + `50/50` nav in `perf-rss-wave4-2026-12-15.json`), and `ae-shell` `reliability_stress`. |
| Native application | **Aux Engine Preview.app** (`dev.auxengine.preview`, Retina 2x UI **+ 2x Retina page rendering** + `SharedSubresourceCache` + `NSMenu` + NTP) | Merged `preview/shell-ui` (`9a9d3cad1`, `ff0d0b232`, `a63bad400`, `f27b4b184`). Verified by `@verifier-2` (`#144`): `RenderOptions::device_scale` wired (`2240x1364` native Retina page copy), SVG-skipping `document_title`, `SharedSubresourceCache` per tab, **58/58** `ae-appkit`+`ae-shell` tests (including `reliability_stress` & 2/2 WindowServer `--ignored`), `NSMenu` bar at `29/29` unsafe ledger, standalone `.app` launch (`plutil -lint`, `codesign --verify --deep --strict`, `backing_scale=2`), live `withaux.com` (`184.6–186.1 MB` RSS, `120 Hz` 0 missed deadlines), 10 showcase PNGs, and `aux-engine-preview-demo.mp4`. |
| DMG | **Verified reproducible script & standalone artifact** (`packaging/macos/build-dmg.sh` -> `out/Aux-Engine-Preview.dmg`, `15M`) | Verified by `@verifier-2` (`#144`) on `f27b4b184`: `hdiutil verify` VALID and isolated DMG-extracted app launch succeeded (`window=created 1120x760`, `frames_presented=1`, `backing_scale=2`). Final end-of-mission DMG rebuild runs after Wave 3/4 runtime/render merges. |
| Security review | **Partial** (automated gates + GH Miri Strict Provenance green; mission review **TBD**) | `cargo xtask ledger` 0 violations (`ae-appkit` 29/29), `cargo-deny` clean, `oxlint` 0/0, `ae-sandbox` tests pass, and GH Actions `Miri Strict Provenance` (`49484664139`) passed (`ae-base`, `ae-ipc-schema`, `ae-testing`, `xtask`). |

---

## Baseline Gate & Infrastructure Checks (`47e5ce484`)

### Local Verification (`cargo xtask verify`)

- **Command**: `CARGO_TARGET_DIR=/Volumes/1TB/aux-engine/target TMPDIR=/Volumes/1TB/aux-engine/target/tmp cargo xtask verify`
- **Outcome**: `EXIT 0` (24m44s under concurrent swarm load)
- **Gates Passed**:
  - `provision-corpora.ts --workspace-tests --verify-only`: 2 corpora (`wpt`, `html5lib-tests`), 0 failures
  - `cargo fmt --all -- --check`
  - `cargo build --workspace --all-targets`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`: 4,164 passed, 0 failed, 8 ignored (218 suites)
  - `ae-specgen --emit` / `--check` determinism gate
  - Corpus smokes (`wpt`, `test262`, `html5lib-tree`, `html5lib-tokenizer`)
  - Parse audits (`test262-parse`, `html5lib-parse`, `wasm-parse`)
  - Differential pixel-rgba8 oracle smoke
  - `cargo check --manifest-path fuzz/Cargo.toml --bins`
  - `cargo-deny check` (`advisories ok, bans ok, licenses ok, sources ok`)
  - `cargo xtask ledger` (`0 violations` across all 54 workspace crates)
  - `pnpm lint` (`oxlint`: 0 warnings, 0 errors across 28 files)
  - `pnpm check:wpt-exclusions`

### Chromium Differential Fixture Smoke (`pnpm compat`)

- **Reference Oracle**: Chrome for Testing `160.0.8195.7` (800×600, 1×)
- **Observed on `47e5ce484`**:
  - `controls/blank`: `blank` (expected `blank`)
  - `controls/match`: `match` (expected `match`)
  - `controls/script-error`: `script-error` (expected `script-error`)
  - `pages/article`: `pixel-difference`
  - `pages/cart`: `match`
  - `pages/dashboard` & `pages/gallery`: `pages/dashboard` hit Chrome `spawnSync` `ETIMEDOUT` at 30s due to concurrent host/Chrome load (`pages/dashboard.chrome.png` was written before timeout; `pages/gallery` did not run after abort). Historical `docs/STATUS.md` record: `cart` match, `gallery` match, `article` 74,467px (delta 238), `dashboard` 1,070px (delta 71).

### GitHub Actions Status (`47e5ce484`)

- **Workflow `CI` (`49458202045`)**:
  - `Verify (macOS arm64)`: **success**
  - `Verify (Linux x86-64)`: **success**
  - `Verify (Linux arm64)`: **success**
  - `Pinned corpora & reference oracles (macOS arm64)`: **success**
  - `Pinned corpora & reference oracles (Linux x86-64)`: **success**
  - `Miri Strict Provenance`: **failure** — `ae-testing --lib` `perf::harness_tests::changed_operation_count_aborts_the_run` failed because Miri does not support `mmap`/`mprotect` with `PROT_NONE` in `ae_gc::cage::CageMapping::reserve`.
- **Workflow `Perf Lab` (`49458201999`)**: **success**

---

## Active Workstreams & Integration Queue

| Branch | Owner | Scope | Status |
| --- | --- | --- | --- |
| `preview/compat-lab` | `@compat-lab` | 100-site manifest, differential runner, HTML dashboard, baselines, interaction fixtures, perf/RSS lab | Phase 1–3, Wave 1–4 (`e64b8fe60`, `bcaef1a55`, `@verifier-2` `#163`) **merged** into `main` (`68/100` meaningful, `42/100` recognizable, `15/20` priority meaningful, `10/20` priority recognizable, `5` timeouts, `12.36s`/`50.2%` Chrome RSS on `withaux.com`) |
| `preview/render-eng` | `@render-eng` | CSS, layout, typography, SVG, paint, raster, `withaux.com` & compat fixes | Phase 1–7 (`65cd9728a`, `64fe009d3`, `95c0c13d1`, `c61d61636`, `413be442c`, `92211bab3`, `ebfa52c4e`, `@verifier-2` `#178`) **merged** into `main` (`673/678` WPT CSS reftests, 0 regressions) |
| `preview/runtime-net` | `@runtime-net` | Networking, `ae-codec`, DOM/WebIDL, `ae-js-vm`/`ae-runtime`, framework bundles | Phase 1 (`9cc24516c`), Increment 2A (`ee90db494`), Increment 2B (`d4b46c2cd`, `@verifier` `#150`), & Increment 2C (`73614c9e0`, `@verifier` `#180`: XHR, JS regex/modules, GC roots, `CDATASection`/`atob`/`btoa`, SVG `var`/mask, `atomic_replaced` aspect-ratio) **merged** into `main` |
| `preview/shell-ui` | `@shell-ui` | Native macOS `ae-shell`/`ae-appkit` UI, shortcuts, NTP, `.app` & `.dmg` packaging | Phase 1–3 (`9a9d3cad1`, `ff0d0b232`, `a63bad400`, `f27b4b184`, `@verifier-2` `#144`) **merged** into `main` (2x Retina page `device_scale`, SVG-skipping `document_title`, DMG, showcase + demo video verified) |
| `preview/docs-release` | `@integrator` | Section 18 public presentation (`README.md`, `COMPATIBILITY-MATRIX.md`, `RELEASE-NOTES-PREVIEW.md`) | Updated `3c7f255f2` on `preview/docs-release` with Wave 4 metrics (ready for final Wave 5 refresh before merge) |
| `preview/miri-ae-testing` | `@integrator` | Fix CI `Miri Strict Provenance` (`ae-testing` mmap gates + `xtask` isolation) | `b9b563ef3` **merged** into `main` (`@verifier-2` approved `#72`) |

---

## Integrated Merges Log

- **2026-12-15 (`47e5ce484`)**: Initial Phase 1 baseline recorded on `main`.
- **2026-12-15 (`7b1be80ce`)**: Recorded verified Priority-20 baseline from `preview/compat-lab` (`baseline-priority-20-2026-12-15.json`); 100-site baseline remains pending.
- **2026-12-15 (`3e7b5ed00`)**: Recorded full 100-site baseline from `preview/compat-lab` (`baseline-100-2026-12-15.json`, pending `preview/compat-lab` review/merge).
- **2026-12-15 (`f1aefa146`)**: Merged `@verifier`-approved `preview/compat-lab` (`#30`): `tools/compat/` live-lab runner, dashboard, `corpus-100.json`, `baseline-priority-20-2026-12-15.json`, and `baseline-100-2026-12-15.json`.
- **2026-12-15 (`7cffa0aed`)**: Merged `@verifier`-approved `preview/compat-lab` Phase 2 (`#37`): light-mode Chrome oracle, interaction probes, `--compare` dashboard deltas, and `baseline-100-clean-2026-12-15.json` (`53/100` meaningful desktop, `22/100` recognizable desktop, `15/100` interaction-ready, `0` crashes).
- **2026-12-15 (`9a9d3cad1`)**: Merged `@verifier`-approved `preview/shell-ui` (`#45`): Retina native macOS chrome, light/dark NTP, Find-in-Page, Zoom, OS clipboard, `withaux.com` scroll/URL `OversizedImage` fix, and `packaging/macos/` (`Aux Engine Preview.app` + `build-dmg.sh`).
- **2026-12-15 (`716b001d7`)**: Merged `@verifier`-approved `preview/compat-lab` Phase 3 (`#53`): `interaction-fixtures/` (`5/5` Chrome, `5/5` Aux initial renders), `perf-rss-lab.ts`, and `perf-rss-baseline-2026-12-15.json` (`local-article` `69.8 MB` / `10.0%` Chrome RSS, `example.com` `89.8 MB` / `12.9%`, `withaux.com` `568.8 MB` / `77.8%`, 500-op stress `0` crashes).
- **2026-12-15 (`65cd9728a`)**: Merged `@verifier`-approved `preview/render-eng` (`#70`): `FontSet` indexing/bitmask, `BackdropFilter`, rounded `BeginClipLayer`/`EndClipLayer`, `ColorFilter`, multi-stop/radial/conic/Oklab gradients, `device_scale`, flex/grid intrinsic sizing, `ae_layout::svg_path`/`collect_svg_node_draws` + `ae_paint::rasterize_svg_draws`, CSS `mask-image` tinting, and `ae_text::decode_woff1_with` (673/678 WPT CSS reftests, 0 regressions).
- **2026-12-15 (`b9b563ef3`)**: Merged `@verifier-2`-approved `preview/miri-ae-testing` (`#72`): gated OS `PROT_NONE`/`PROT_EXEC` `mmap` tests in `crates/ae-testing` out of Miri and enabled `-Zmiri-disable-isolation` for `xtask` ledger fixture I/O in `.github/workflows/ci.yml` (`ae-base` 4/4, `ae-ipc-schema` 4/4, `ae-testing` 117/117, `xtask` 5/5 Miri green).
- **2026-12-15 (`ff0d0b232`)**: Merged `@verifier-2`-approved `preview/shell-ui` Phase 2 (`#73`): native macOS `NSMenu` bar (`29/29` unsafe ledger), focus/hover/tab-scroll UI polish, `reliability_stress` (500+ mixed ops + 3 OOPIF crash-recovery cycles), DMG hardening, and `clipboard.rs` Linux `-D warnings` fix.
- **2026-12-15 (`27a4aa07a`)**: Merged `@verifier-2`-approved `preview/compat-lab` Wave 1 checkpoint (`#86`): `wave1-priority-20-2026-12-15.json` (`15/20` meaningful desktop, `4/20` recognizable desktop, `43.4` mean fidelity, `+7.7` desktop, `0` crashes) and `perf-rss-wave1-2026-12-15.json` (`withaux.com` `7517ms -> 6308ms`).
- **2026-12-15 (`9cc24516c`)**: Merged `@verifier`-approved `preview/runtime-net` (`#94`): `CanvasRenderingContext2D` (`ae-dom`/`ae-js-vm`), `Window` scroll/geometry utilities, `MediaQueryList` `EventTarget`, `reportError`, `getElementsByName`, JPEG/GIF/WebP decoding, HTTP/2 `WINDOW_UPDATE`/EOF retry/64KiB headers, `SharedSubresourceCache`, `ae-js-syntax` scope decl flags, and `nomodule` skipping (`1,320/1,320` CI Test262 cases / 0 regressions).
- **2026-12-15 (`64fe009d3`)**: Merged `@verifier-2`-approved `preview/render-eng` (`#95`): CoW `Arc<CustomInner>` custom properties, tight `LayerSurface` bounds + backdrop-aware `ClipLayer`, `flex`/`flex-flow` expansion, flex/grid `min-height`/`min-width` + containment + `nowrap`/`pre` `min-content`, Flexbox §4.1 static position, and flex/grid `z-index` stacking contexts (`673/678` WPT CSS reftests, 0 regressions).
- **2026-12-15 (`131f6b27d`)**: Merged `@verifier-2`-approved `preview/compat-lab` Wave 2 (`#105`): script/console/resource error extraction in `tools/compat/`, `wave2-priority-20-2026-12-15.json` (`13/20` meaningful desktop, `5/20` recognizable desktop, `7/20` interaction-ready, `0` crashes, `3` timeouts), and `perf-rss-wave2-2026-12-15.json` (`live-withaux-com` `367.1 MB` = `50.5%` of Chrome `726.5 MB`).
- **2026-12-15 (`a63bad400`)**: Merged `@verifier`-approved `preview/shell-ui` (`#107`): per-tab `SharedSubresourceCache` wired into `RenderOptions::subresource_cache` with `Cmd+Shift+R` cache clearing, verified standalone DMG launch (`backing_scale=2`, `57/57` `ae-appkit`+`ae-shell` tests including 2/2 WindowServer `--ignored`).
- **2026-12-15 (`95c0c13d1`)**: Merged `@verifier-2`-approved `preview/render-eng` Phase 3 (`#115`): missing-endpoint `@keyframes` interpolation (`ae-style`), CSS `background` position-only/single-image `background-color: transparent` reset + initial `auto`/`0% 0%` tiling, `absolute_inline_content` shrink-to-fit + replaced inline child sizing (`stripe.com`/`github.com`), and gradient `mask-image` alpha/luminance modulation (`developer.mozilla.org`), holding `673/678` WPT CSS reftests with 0 regressions.
- **2026-12-15 (`ee90db494`)**: Merged `@verifier`-approved `preview/runtime-net` Increment 2A (`#126`): inline SVG vector lowering (`collect_svg_node_draws` + `ae_paint::rasterize_svg_draws` — `withaux.com`/`linear.app`/`rust-lang.org` at `0` unsupported SVG elements), CSS `mask-image: url()` prefetch, WOFF1 `@font-face` + `face_index`, `RenderOptions::device_scale`, single-select `<select>`, RFC 2397 `data:` URLs, `WebStorageRuntime`, `document.cookie`, `PerformanceTiming`, `FontFaceSet` setlike, `MessageChannel`/`MessagePort`, and `--probe-interactions` CLI telemetry (`1,320/1,320` CI Test262 / 0 regressions).
- **2026-12-15 (`e64b8fe60`)**: Merged `@verifier`-approved `preview/compat-lab` Wave 3 (`#138`): `--probe-interactions` runner/scoring/dashboard wiring, `wave3-100-2026-12-15.json` (`63/100` meaningful desktop, `40/100` recognizable desktop, `43/100` interactive, `8/20` priority recognizable, `0` crashes), `interaction-fixtures-wave3-2026-12-15.json` (`5/5` Chrome, `5/5` Aux initial, `5/5` probes), and `perf-rss-wave3-2026-12-15.json` (`live-withaux-com` `365.0 MB` = `50.3%` Chrome tree, `local-article` `269ms`/`70.9 MB`).
- **2026-12-15 (`c61d61636`)**: Merged `@verifier-2`-approved `preview/render-eng` Phase 4 (`#142`): HTML presentational attribute hints (`ae-style/src/resolver/presentational.rs` at pre-layer Author precedence with ShareKey hashing + quirks-mode table reset), empty/sized `<tr>` height (`ae-layout/src/table.rs`), and non-positioned inline horizontal margins (`ae-layout/src/block.rs` + `inline.rs`, `1,667` passed, `673/678` WPT CSS reftests, 0 regressions).
- **2026-12-15 (`f27b4b184`)**: Merged `@verifier-2`-approved `preview/shell-ui` Phase 3 (`#144`): wired `RenderOptions::device_scale` (`2240x1364` native 2x Retina page copy), fixed `document_title` pre-order traversal skipping `<svg>` subtrees, verified standalone DMG (`58/58` `ae-appkit`+`ae-shell` tests incl. 2/2 WindowServer `--ignored`), and captured Retina showcase PNGs + `aux-engine-preview-demo.mp4`.
- **2026-12-15 (`d4b46c2cd`)**: Merged `@verifier`-approved `preview/runtime-net` Increment 2B (`#150`): GC safepoint callback roots (`NodeList`/`DOMTokenList`/`FormData`/`Headers`/`URLSearchParams.forEach` + observers), CSS `url(...)` stylesheet-base resolution (`apple.com` resource failures `7 -> 1`), `<input type="submit">` auto-width fix, non-fatal `pump_animation_frames` errors (`react.dev` `1391` display items, `739` glyph runs, `post_interaction_errors=0`) + frame cache reuse, `Document.importNode`, and pinned production `react@19.3.1` + `vue@3.5.47` + `svelte@5.61.1` integration tests (`3/3` pass; `1,320/1,320` CI Test262 / 0 regressions).
- **2026-12-15 (`cef532be9`)**: Updated `package.json` `pnpm lint` (`oxlint --ignore-pattern 'crates/ae-runtime/tests/fixtures/**'`) so `oxlint` skips vendored minified framework test bundles while verifying all 37 repo JS/TS files (`4,237` workspace tests passed across `220` suites).
- **2026-12-15 (`413be442c`)**: Merged `@verifier-2`-approved `preview/render-eng` Phase 5 (`#157`): quadratic `RuleIndex` removal, allocation-free `StyleBloom::push_with`, `CustomProperties::from_overlay` unchanged-entry pruning, `PreExpandedInput`, and pass-local `LayoutCache` memoizing intrinsic widths/block layouts/`ShapedText`/`UsedStyle` (`withaux.com` `36.77s -> 11.71s` **3.08x** speedup with byte-identical PNG; `1,672` tests passed; `673/678` WPT CSS reftests, 0 regressions).
- **2026-12-15 (`bcaef1a55`)**: Merged `@verifier-2`-approved `preview/compat-lab` Wave 4 (`#163`): `wave4-100-2026-12-15.json` (**68/100** meaningful desktop, **42/100** recognizable desktop, **15/20** priority meaningful, **10/20** priority recognizable, `44.6` mean fidelity, `0` crashes, **5** timeouts), `perf-rss-wave4-2026-12-15.json` (`live-withaux-com` `12.36s` warm / `368.3 MB` = `50.2%` Chrome tree, `450/450` serve @ `3,750 ops/s` + `50/50` nav), and `interaction-fixtures-wave4-2026-12-15.json` (`5/5` Chrome, `5/5` Aux initial, `5/5` probes).
- **2026-12-15 (`92211bab3`)**: Merged `@verifier-2`-approved `preview/render-eng` Phase 6 (`#166`): SVG presentation attributes (`SVG_NS`) + `stroke` `<paint>` + `DynamicColor::CurrentColor` `"currentcolor"` serialization (`stripe.com` + 7 partner logos, `linear.app` logo), `animation-timeline: scroll(...)`/`none`, and `clip-path: inset(... [round ...])` (`linear.app` takeover banner; `1,676` tests passed, `673/678` WPT CSS reftests, 0 regressions).
- **2026-12-15 (`ebfa52c4e`)**: Merged `@verifier-2`-approved `preview/render-eng-p7` Phase 7 (`#178`): CSS Grid §11.7.1 indefinite `fr` sizing (`grid-rows-*`), Box Sizing 4 `aspect-ratio` cross-axis transfer, `-webkit-backdrop-filter` alias, `calc()`/`min()`/`max()`/`clamp()` in `scale()`/`number()`, multi-layer `background-image` (`url()`+gradients, `no-repeat`/`cover`/`contain`, `<position>`), and `background-clip: text` (`ClippedTextBackground` alpha mask; `postgresql.org`, `astro.build`, `radix-ui.com`; `1,682` tests passed, `673/678` WPT CSS reftests, 0 regressions).
- **2026-12-15 (`73614c9e0`)**: Merged `@verifier`-approved `preview/runtime-net-2c` Increment 2C (`#180`): WHATWG `XMLHttpRequest` + `ProgressEvent` (`google.com` 0 XHR err), JS regex/lexer state (`openai.com` 0/128 errors), `<script type="module">` + dynamic `import()` + `PageModuleState`, GC safepoint roots, `CDATASection` (`youtube.com` 0/39 errors), `atob`/`btoa` + `PromiseRejectionEvent` (`archive.org` 5/5 0 err), SVG `var`/mask (`stripe.com` `unsupported_svg_elements` `49 -> 1`, 0 script errors), and `atomic_replaced` single-axis `auto` aspect-ratio scaling (`1,320/1,320` CI Test262 / 0 regressions).
