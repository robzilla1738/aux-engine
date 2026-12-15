# Aux Engine — Public Research Preview Status

> Live integration and release readiness dashboard for the **Aux Engine Public Research Preview** (`main` branch, `/Volumes/1TB/aux-engine`).
>
> Policy: Only directly verified measurements from `main` (or explicitly labeled interim/historical baselines) are recorded here. Any unmeasured or unmerged target is marked **TBD**.

## Current Baseline Snapshot

- **Branch**: `main`
- **Verified Commit**: `47e5ce48465267034b8d2faf1e1cc2f7cf5acc48` (`47e5ce484`)
- **Remote**: `https://github.com/robzilla1738/aux-engine.git` (`origin/main`)
- **Host**: macOS arm64 (`rustc 1.99.0`, `cargo-deny`, `node`, `pnpm 11.28.12`, `oxlint 1.95.0`)
- **Last Full `cargo xtask verify` on `main`**: **PASS** (`4,164` passed, `0` failed, `8` ignored across `218` suites; `0` unsafe-ledger violations; `0` oxlint warnings/errors; `cargo-deny` clean)

---

## Research Preview Metrics

| Metric | Current Verified Status (`main` @ `b9b563ef3` + `ff0d0b232` merged) | Notes & Provenance |
| --- | --- | --- |
| Meaningful website renders | **53 / 100** desktop, **57 / 100** narrow, **49 / 100** both (`baseline-100-clean`); **14 / 20** desktop, **13 / 20** narrow (`baseline-priority-20`) | [baseline-100-clean-2026-12-15.json](../evidence/compat-lab/baseline-100-clean-2026-12-15.json) (Chrome `160.0.8195.7`, light-mode oracle, concurrency=2, 45s cap): 87/100 Chrome reachable, 12 challenge/auth walls, 71/100 desktop PNGs (73/100 narrow), 53/100 meaningful desktop, 57/100 narrow, 14 timeouts. Initial 4x/30s run (`baseline-100-2026-12-15.json`): 45/100 desktop. Sequential 45s Priority-20: 14/20 desktop. |
| Recognizably correct layouts | **22 / 100** desktop, **28 / 100** narrow, **16 / 100** both (`baseline-100-clean`); **3 / 20** priority desktop (`baseline-100-clean`) | `baseline-100-clean-2026-12-15.json`: 22/100 desktop, 28/100 narrow, mean visual fidelity 34.0 desktop / 35.4 narrow (up from 7/100 and 22.3 in initial 4x/30s dark-oracle run). |
| Successful interaction journeys | **15 / 100** headlessly interaction-ready (`baseline-100-clean`); **5 / 5** local interaction fixture initial renders (`0` script errors); native/probe journeys **TBD** | `baseline-100-clean-2026-12-15.json`: 15/100 desktop meaningful renders with 0 script/resource errors. [interaction-fixtures-baseline-2026-12-15.json](../evidence/compat-lab/interaction-fixtures-baseline-2026-12-15.json): 5/5 Chrome CDP journeys, 5/5 Aux initial renders (`0` script errors, SSIM `0.893–0.951`), awaiting `--probe-interactions` flag. Headless 8-step `ae-shell replay` & `ae-shell` 10/10 interactive input tests pass. |
| Priority websites reviewed | **20 / 20** | Captured in `baseline-priority-20-2026-12-15.json` (14/20 meaningful, 1/20 recognizable) and `baseline-100-clean-2026-12-15.json` (12/20 meaningful desktop, 3/20 recognizable desktop, 3 priority timeouts). |
| Strong priority website results | **0 / 20** (3/20 recognizable in `baseline-100-clean`) | Priority recognizable desktop moved 1 -> 3 in light-theme clean run (`baseline-100-clean-2026-12-15.json`); 0 strong results at baseline. |
| CSS reftests | **673 / 678 passed** (`672` pixel-identical) | Verified by `@verifier` (`#70`) on `65cd9728a` (`reftest_ratchet.py`, 0 regressions) and baseline receipts in [evidence/reftests/](../evidence/reftests/): `css-color` 318/321 (317 exact, 2 fail, 1 skip), `css-display` 224/226 (224 exact, 2 fail), `css-nesting` 17/17, `css-shadow` 114/114. |
| Tier 0 Test262 | **52,336 / 52,336 passed** (`100.000%`) | Verified full runnable corpus at pinned revision `380d42b73e4b` ([STATUS.md](STATUS.md#full-test262-run)); excludes 1,495 staging and 286 fixtures; interpreter (Tier 0) only. |
| Native JS execution | **1,050 / 1,328** (9-dir CI subset); full corpus **TBD** | Verified 9-directory CI subset ([evidence/test262-*-all.json](../evidence/), [STATUS.md](STATUS.md#javascript-call-optimization)): Tier 0 1,328/1,328; distinct native cases 1,050/1,328 (Tier 1: 377, Tier 2: 1,050, Tier 3: 863; 179 divergent due to unavailable tiers). |
| Workspace tests | **4,183 passed, 0 failed, 8 ignored** (`218` suites) on `0edd49fd4`; re-verifying merged `b9b563ef3` + `ff0d0b232` | Verified via `cargo xtask verify` on `0edd49fd4` (macOS arm64); re-running `cargo xtask verify` after merging `preview/miri-ae-testing` (`b9b563ef3`) and `preview/shell-ui` Phase 2 (`ff0d0b232`, adds `reliability_stress`). |
| Browser crashes | **0** (local checks, Priority-20, 100-site, & 500-op headless/shell stress) | 0 crashes across workspace tests, `pnpm compat`, Priority-20, initial/clean 100-site baselines, 500-op headless stress (`perf-rss-baseline-2026-12-15.json`), and `ae-shell` `reliability_stress` (500+ mixed ops + 3 OOPIF child crash-recovery cycles). |
| Native application | **Aux Engine Preview.app** (`dev.auxengine.preview`, Retina 2x UI + `NSMenu` + NTP + shortcuts + 500-op stress) | Merged from `preview/shell-ui` (`9a9d3cad1` + `ff0d0b232`). Verified by `@verifier` (`#45`) & `@verifier-2` (`#73`): 54/54 `ae-appkit`+`ae-shell` tests (including `reliability_stress`), 2/2 WindowServer `--ignored` tests, `NSMenu` bar at `29/29` unsafe ledger, standalone `.app` launch (`plutil -lint`, `codesign --verify --deep --strict`, `backing_scale=2`). Page `device_scale` + `SharedSubresourceCache` wiring pending `@runtime-net`. |
| DMG | **Verified reproducible script** (`packaging/macos/build-dmg.sh` -> `out/Aux-Engine-Preview.dmg`) | Merged from `preview/shell-ui` (`9a9d3cad1` + `ff0d0b232`). Verified by `@verifier` (`#45`) & `@verifier-2` (`#73`): `hdiutil verify` VALID and isolated DMG-extracted app launch succeeded (`frames_presented=1`, `backing_scale=2`). Final release DMG artifact pending end-of-mission build. |
| Security review | **Partial** (automated gates + Miri Strict Provenance green; mission review **TBD**) | `cargo xtask ledger` 0 violations (`ae-appkit` 29/29), `cargo-deny` clean, `oxlint` 0/0, `ae-sandbox` tests pass. `preview/miri-ae-testing` (`b9b563ef3`) merged: `ae-base` (4/4), `ae-ipc-schema` (4/4), `ae-testing` (117/117), and `xtask` (5/5) pass under Miri strict provenance; full GH Actions re-check pending push. |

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
| `preview/compat-lab` | `@compat-lab` | 100-site manifest, differential runner, HTML dashboard, baselines, interaction fixtures, perf/RSS lab | Phase 1 (`f1aefa146`), Phase 2 (`7cffa0aed`), & Phase 3 (`716b001d7`) **merged** into `main` (`@verifier` approved `#30`, `#37`, `#53`) |
| `preview/render-eng` | `@render-eng` | CSS, layout, typography, SVG, paint, raster, `withaux.com` & compat fixes | Phase 1 (`5a1339ca8..65cd9728a`) **merged** into `main` (`@verifier` approved `#70`); Phase 2 RSS/CSS/layout fixes active |
| `preview/runtime-net` | `@runtime-net` | Networking, `ae-codec`, DOM/WebIDL, `ae-js-vm`/`ae-runtime`, framework bundles | Active (`withaux.com` 66.1s -> 10.0s, 0 script_errors; wiring SVG/`woff1`/`device_scale`) |
| `preview/shell-ui` | `@shell-ui` | Native macOS `ae-shell`/`ae-appkit` UI, shortcuts, NTP, `.app` & `.dmg` packaging | Phase 1 (`9a9d3cad1`) & Phase 2 (`ff0d0b232`) **merged** into `main` (`@verifier` `#45`, `@verifier-2` `#73`); Retina page `device_scale` + `SharedSubresourceCache` queued |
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
