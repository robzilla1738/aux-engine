# Aux Engine — Public Research Preview Status

> Live integration and release readiness dashboard for the **Aux Engine Public Research Preview** (`main` branch, `/Volumes/1TB/aux-engine`).
>
> Policy: Only directly verified measurements from `main` (or explicitly labeled interim/historical baselines) are recorded here. Any unmeasured or unmerged target is marked **TBD**.

## Current Baseline Snapshot

- **Branch**: `main`
- **Verified Commit**: `6bcfca25e` (merged `7aa6eb7b3` + `a6238a15f` + `c3e25adfa`, running final verification)
- **Remote**: `https://github.com/robzilla1738/aux-engine.git` (`origin/main`)
- **Host**: macOS arm64 (`rustc 1.99.0`, `cargo-deny`, `node`, `pnpm 11.28.12`, `oxlint 1.95.0`)
- **Last Full `cargo xtask verify` on `main`**: **PASS** on `6bcfca25e` (`4,260` passed, `0` failed, `8` ignored across `220` suites; `0` unsafe-ledger violations; `0` oxlint warnings/errors; `cargo-deny` clean); running final `cargo xtask verify` after merging `preview/compat-lab` Wave 5 (`7aa6eb7b3`), `preview/docs-release` (`a6238a15f`), and `preview/miri-layout-cache` (`c3e25adfa`)

---

## Research Preview Metrics

| Metric | Current Verified Status (`main` @ `7aa6eb7b3` Wave 5 merged) | Notes & Provenance |
| --- | --- | --- |
| Meaningful website renders | **66 / 100** desktop, **70 / 100** narrow, **65 / 100** both (`wave5-100`; peaked **68 / 100** desktop in `wave4-100`); **14 / 20** priority desktop | Wave 5 100-site ([wave5-100-2026-12-15.json](../evidence/compat-lab/wave5-100-2026-12-15.json), on `6bcfca25e`): **66/100** meaningful desktop (`+13` vs `baseline-100-clean` `53/100`), **70/100** narrow, **65/100** both, `81/100` desktop PNGs (`83/100` narrow), `7` timeouts, `0` crashes (`87` Chrome-reachable, `12` challenge walls). Note: enabling `<script type="module">` exposed unmapped bare module specifiers & module hydration fuel limits on a few sites (`wave4-100` reached `68/100`). |
| Recognizably correct layouts | **43 / 100** desktop, **41 / 100** narrow, **36 / 100** both (`wave5-100`); **10 / 20** priority desktop | Wave 5 100-site (`wave5-100-2026-12-15.json`): **43/100** recognizable desktop (**`+21`** vs `baseline-100-clean` `22/100`; progressed `7 -> 22 -> 40 -> 42 -> 43`), **41/100** narrow, **36/100** both; **10/20** priority desktop; mean fidelity **45.5** desktop / **44.7** narrow (`+11.5` desktop vs `34.0`); [perf-rss-wave5-2026-12-15.json](../evidence/compat-lab/perf-rss-wave5-2026-12-15.json): `local-article` `198ms`/`70.6 MB` (`10.0%`), `live-example-com` `558ms`/`74.6 MB` (`10.7%`), `live-withaux-com` `12,469ms`/`379.9 MB` (`52.1%` of Chrome `728.7 MB`). |
| Successful interaction journeys | **26 / 100** (`wave5-100`; peaked **43 / 100** in `wave3-100`, **40 / 100** in `wave4-100`) headlessly interactive; **5 / 5** local interaction fixtures (`--probe-interactions`); native journeys pass unit + replay | [interaction-fixtures-wave5-2026-12-15.json](../evidence/compat-lab/interaction-fixtures-wave5-2026-12-15.json): **5/5** Chrome CDP journeys, **5/5** Aux initial renders (`0` script errors, SSIM `0.8936–0.9735`), and **5/5** Aux `--probe-interactions` (`412–1540ms`). In `wave5-100`, executing `<script type="module">` surfaced real module-specifier/hydration errors on sites where scripts were previously skipped (`26/100` zero-error meaningful renders). Headless 8-step `ae-shell replay` (both `--ipc-worker` and Seatbelt `ae-renderer`) & `ae-shell` 10/10 interactive input tests pass. |
| Priority websites reviewed | **20 / 20** | Wave 5 (`wave5-100-2026-12-15.json`): **14/20** meaningful desktop, **10/20** recognizable desktop (`rust-lang.org` `75.6`, `apple.com` `69.8`, `withaux.com` `69.7`, `react.dev` `69.7`, `github.com/rust-lang/rust` `66.7`, `vercel.com` `64.2`, `stripe.com` `63.2`, `developer.mozilla.org` `60.6`, `news.ycombinator.com` `71.4`, `wikipedia.org` `59.5`; plus `linear.app` `73.0` SSIM `0.804`), **0** crashes. |
| Strong priority website results | **0 / 20** (`10 / 20` recognizable in `wave5-100`) | Priority recognizable desktop progressed `1` (`baseline-priority-20`) -> `3` (`baseline-100-clean`) -> `4` (`wave1`) -> `5` (`wave2`) -> `8` (`wave3`) -> **`10`** (`wave4`/`wave5`); 0 >=80 "strong" scores yet (aspirational target remains open). |
| CSS reftests | **673 / 678 passed** (`672` pixel-identical) | Verified by `@verifier` (`#70`) on `65cd9728a` (`reftest_ratchet.py`, 0 regressions) and baseline receipts in [evidence/reftests/](../evidence/reftests/): `css-color` 318/321 (317 exact, 2 fail, 1 skip), `css-display` 224/226 (224 exact, 2 fail), `css-nesting` 17/17, `css-shadow` 114/114. |
| Tier 0 Test262 | **52,336 / 52,336 passed** (`100.000%`) | Verified full runnable corpus at pinned revision `380d42b73e4b` ([STATUS.md](STATUS.md#full-test262-run)); excludes 1,495 staging and 286 fixtures; interpreter (Tier 0) only. |
| Native JS execution | **1,050 / 1,328** (9-dir CI subset); full corpus **TBD** | Verified 9-directory CI subset ([evidence/test262-*-all.json](../evidence/), [STATUS.md](STATUS.md#javascript-call-optimization)): Tier 0 1,328/1,328; distinct native cases 1,050/1,328 (Tier 1: 377, Tier 2: 1,050, Tier 3: 863; 179 divergent due to unavailable tiers). |
| Workspace tests | **4,260 passed, 0 failed, 8 ignored** (`220` suites) on `6bcfca25e`; verifying final `main` (`7aa6eb7b3` + `a6238a15f` + `c3e25adfa`) | Verified via `cargo xtask verify` on `6bcfca25e` (macOS arm64). On `cf0c2c2a7`/`5609ce7a9`: `CI` **6/6 jobs green** (`49499170296`). On `aec08e091`: `Perf Lab` (`49523009760`) **3/3 jobs green**. `Verify` across macOS/Linux x86-64/Linux arm64 green on `49526268354`; `c3e25adfa` merged the `.addr()` strict-provenance fix in `crates/ae-layout/src/cache.rs` (local `cargo +nightly miri test` + `-D implicit_provenance_casts` green). Re-running final `cargo xtask verify` now. |
| Browser crashes | **0** (local checks, Priority-20, 100-site Wave 5, & 500-op headless/shell stress) | 0 crashes across workspace tests, `pnpm compat`, Priority-20, Wave 5 100-site (`wave5-100-2026-12-15.json`), Wave 5 500-op headless stress (`450/450` serve @ `3,846 ops/s`, `27.4 MB` + `50/50` nav in `perf-rss-wave5-2026-12-15.json`), and `ae-shell` `reliability_stress`. |
| Native application | **Aux Engine Preview.app** (`dev.auxengine.preview`, 2x Retina UI + 2x Retina page rendering + `SharedSubresourceCache` + `NSMenu` + NTP) | Merged `preview/shell-ui` (`9a9d3cad1`..`f27b4b184`). Wave 5 RC built on `6bcfca25e` (`#186`): `/Volumes/1TB/aux-engine/out/Aux Engine Preview.app` (`34M`, `codesign --verify --deep --strict` pass, `plutil -lint` OK, `120 Hz` 0 missed deadlines, `239.6–242.1 MB` RSS), 12 showcase PNGs (`out/showcase/`), and `out/aux-engine-preview-demo.mp4` (`3.7M`, `31.63s` 2240x1520 H.264 30fps). |
| DMG | **Verified Wave 5 RC DMG** (`/Volumes/1TB/aux-engine/out/Aux-Engine-Preview.dmg`, `15M`) | Built & verified on `6bcfca25e` (`#186`, sha256 `2fbd8e35f107c66fde81f837e1c7dc8a7a81b08aa2a55a081a7d7c7e2abeb039`): `hdiutil verify` VALID and isolated DMG-extracted launch passed (`verify-standalone.sh`: `window=created 1120x760 title=New Tab chrome=78`, `frames_presented=1`, `backing_scale=2`). |
| Security review | **Approved for Public Research Preview** (`@verifier` `#185` on `6bcfca25e`); external red-team audit **TBD** | `@verifier` (`#185`) audited cumulative diff `47e5ce484..6bcfca25e`: `0` browser-delegation/hack/stub/`unwrap` violations, `cargo xtask ledger` `0` violations across `55` crates (`45` Tier 0 at `0/0`, `10` Tier 1/2 at `185` total), `cargo-deny` clean, `ae-shell replay` Seatbelt `EPERM`/`EACCES` + `8/8` isolation pass. Experimental boundaries documented in `docs/RELEASE-NOTES-PREVIEW.md` (do NOT use for sensitive/authenticated browsing). |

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
| `preview/compat-lab` | `@compat-lab` | 100-site manifest, differential runner, HTML dashboard, baselines, interaction fixtures, perf/RSS lab | Phase 1–3 & Wave 1–5 (`7aa6eb7b3`, `@verifier-2` `#190`) **merged** into `main` (**43/100** recognizable, **66/100** meaningful, **10/20** priority recognizable, `45.5` fidelity, `5/5` probes, `0` crashes) |
| `preview/render-eng` | `@render-eng` | CSS, layout, typography, SVG, paint, raster, `withaux.com` & compat fixes | Phase 1–7 (`65cd9728a`..`ebfa52c4e`, `@verifier-2` `#178`) **merged** into `main` (`673/678` WPT CSS reftests, 0 regressions) |
| `preview/runtime-net` | `@runtime-net` | Networking, `ae-codec`, DOM/WebIDL, `ae-js-vm`/`ae-runtime`, framework bundles | Phase 1–2C (`9cc24516c`..`73614c9e0`, `@verifier` `#180`) **merged** into `main` |
| `preview/shell-ui` | `@shell-ui` | Native macOS `ae-shell`/`ae-appkit` UI, shortcuts, NTP, `.app` & `.dmg` packaging | Phase 1–3 (`9a9d3cad1`..`f27b4b184`) **merged** into `main`; Wave 5 RC `.app` + `.dmg` + walkthrough MP4 + 12 showcase PNGs built & verified on `6bcfca25e` (`#186`) |
| `preview/docs-release` | `@integrator` | Section 18 public presentation (`README.md`, `COMPATIBILITY-MATRIX.md`, `RELEASE-NOTES-PREVIEW.md`) | `a6238a15f` (`@verifier-2` `#195`) **merged** into `main` |
| `preview/miri-layout-cache` | `@integrator` | Fix CI `Miri Strict Provenance` `.addr()` strict-provenance casts in `ae-layout/src/cache.rs` | `c3e25adfa` (`@verifier` `#197`) **merged** into `main` (`ae-base` 4/4, `ae-ipc-schema` 4/4, `ae-testing` 117/117, `xtask` 5/5, `ae-layout` 542/542) |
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
- **2026-12-15 (`7aa6eb7b3`)**: Merged `@verifier-2`-approved `preview/compat-lab` Wave 5 (`#190`): `cdp-oracle.ts` `httpStatus=0` retry, `wave5-100-2026-12-15.json` (**43/100** recognizable desktop, **66/100** meaningful desktop, **14/20** & **10/20** priority, `45.5` fidelity, `0` crashes, `7` timeouts), `perf-rss-wave5-2026-12-15.json` (`live-withaux-com` `12,469ms`/`379.9 MB` = `52.1%` Chrome tree, `450/450` serve @ `3,846 ops/s` + `50/50` nav), and `interaction-fixtures-wave5-2026-12-15.json` (`5/5` Chrome, `5/5` Aux initial, `5/5` probes). Also recorded `@verifier` Security & Architecture Audit (`#185`, Approved for Research Preview) and `@shell-ui` Wave 5 RC `.app`/`.dmg`/demo MP4 (`#186`) on `6bcfca25e`.
- **2026-12-15 (`a6238a15f`)**: Merged `@verifier-2`-approved `preview/docs-release` (`#195`): refreshed `README.md`, `docs/COMPATIBILITY-MATRIX.md`, and `docs/RELEASE-NOTES-PREVIEW.md` with baseline-to-Wave-5 metrics, `#185` Security Audit, `#186` `.app`/`.dmg`/`sha256` RC artifacts, candid limitations, and clean-room + AI-assisted disclosure.
- **2026-12-15 (`c3e25adfa`)**: Merged `@verifier`-approved `preview/miri-layout-cache` (`#197`): replaced 4 `as usize` casts in `crates/ae-layout/src/cache.rs` with `.addr()` (`ae-layout` `542/542`, nightly `-D implicit_provenance_casts` clean, `cargo +nightly miri test` `131/131` across `ae-base`/`ae-ipc-schema`/`ae-testing`/`xtask`/`ae-layout` cache test).
