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

| Metric | Current Verified Status (`main` @ `7cffa0aed` merged) | Notes & Provenance |
| --- | --- | --- |
| Meaningful website renders | **53 / 100** desktop, **57 / 100** narrow, **49 / 100** both (`baseline-100-clean`); **14 / 20** desktop, **13 / 20** narrow (`baseline-priority-20`) | [baseline-100-clean-2026-12-15.json](../evidence/compat-lab/baseline-100-clean-2026-12-15.json) (Chrome `160.0.8195.7`, light-mode oracle, concurrency=2, 45s cap): 87/100 Chrome reachable, 12 challenge/auth walls, 71/100 desktop PNGs (73/100 narrow), 53/100 meaningful desktop, 57/100 narrow, 14 timeouts. Initial 4x/30s run (`baseline-100-2026-12-15.json`): 45/100 desktop. Sequential 45s Priority-20: 14/20 desktop. |
| Recognizably correct layouts | **22 / 100** desktop, **28 / 100** narrow, **16 / 100** both (`baseline-100-clean`); **3 / 20** priority desktop (`baseline-100-clean`) | `baseline-100-clean-2026-12-15.json`: 22/100 desktop, 28/100 narrow, mean visual fidelity 34.0 desktop / 35.4 narrow (up from 7/100 and 22.3 in initial 4x/30s dark-oracle run). |
| Successful interaction journeys | **15 / 100** headlessly interaction-ready (`baseline-100-clean`); native/action journeys **TBD** | `baseline-100-clean-2026-12-15.json`: 15/100 desktop pages achieved meaningful render with 0 script/resource errors (`interactionReadyDesktop`); real-site click/scroll/form journeys and native macOS interactive journeys pending. Headless 8-step `ae-shell replay` passes in workspace tests. |
| Priority websites reviewed | **20 / 20** | Captured in `baseline-priority-20-2026-12-15.json` (14/20 meaningful, 1/20 recognizable) and `baseline-100-clean-2026-12-15.json` (12/20 meaningful desktop, 3/20 recognizable desktop, 3 priority timeouts). |
| Strong priority website results | **0 / 20** (3/20 recognizable in `baseline-100-clean`) | Priority recognizable desktop moved 1 -> 3 in light-theme clean run (`baseline-100-clean-2026-12-15.json`); 0 strong results at baseline. |
| CSS reftests | **673 / 678 passed** (`672` pixel-identical) | Verified baseline receipts in [evidence/reftests/](../evidence/reftests/): `css-color` 318/321 (317 exact, 2 fail, 1 skip), `css-display` 224/226 (224 exact, 2 fail), `css-nesting` 17/17, `css-shadow` 114/114. |
| Tier 0 Test262 | **52,336 / 52,336 passed** (`100.000%`) | Verified full runnable corpus at pinned revision `380d42b73e4b` ([STATUS.md](STATUS.md#full-test262-run)); excludes 1,495 staging and 286 fixtures; interpreter (Tier 0) only. |
| Native JS execution | **1,050 / 1,328** (9-dir CI subset); full corpus **TBD** | Verified 9-directory CI subset ([evidence/test262-*-all.json](../evidence/), [STATUS.md](STATUS.md#javascript-call-optimization)): Tier 0 1,328/1,328; distinct native cases 1,050/1,328 (Tier 1: 377, Tier 2: 1,050, Tier 3: 863; 179 divergent due to unavailable tiers). |
| Workspace tests | **4,164 passed, 0 failed, 8 ignored** (`218` suites) | Verified directly via `cargo xtask verify` on `main` (`47e5ce484`, macOS arm64). |
| Browser crashes | **0** (local checks, Priority-20, & clean 100-site baseline) | 0 crashes across workspace tests, `pnpm compat` checks, Priority-20, initial 100-site, and clean 100-site (`baseline-100-clean-2026-12-15.json`: 0 crashes, 14 timeouts). Native interactive browser crash checks pending. |
| Native application | **Prototype** (`ae-shell window`); standalone `.app` **TBD** | `ae-shell window` opens a native `NSWindow` via `ae-appkit` (`29/29` unsafe ledger). Interactive `withaux.com` scroll/URL & Retina scaling fixes and standalone `Aux Engine Preview.app` packaging in progress on `preview/shell-ui`. |
| DMG | **TBD** | Reproducible `Aux-Engine-Preview.dmg` packaging (`packaging/macos/`) pending `preview/shell-ui`. |
| Security review | **Partial** (automated gates green; mission review **TBD**) | `cargo xtask ledger` 0 violations, `cargo-deny` clean, `oxlint` 0/0, `ae-sandbox` tests pass. Note: GitHub Actions `Miri Strict Provenance` fails in `ae-testing` (`perf::harness_tests::changed_operation_count_aborts_the_run` via `ae_gc::cage::CageMapping::reserve` `PROT_NONE` `mmap`). |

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
| `preview/compat-lab` | `@compat-lab` | 100-site manifest, differential runner, HTML dashboard, priority-20 & 100-site baselines | Phase 1 (`f1aefa146`) & Phase 2 (`7cffa0aed`) **merged** into `main` (`@verifier` approved `#30`, `#37`) |
| `preview/render-eng` | `@render-eng` | CSS, layout, typography, SVG, paint, raster, `withaux.com` & compat fixes | Active |
| `preview/runtime-net` | `@runtime-net` | Networking, `ae-codec`, DOM/WebIDL, `ae-js-vm`/`ae-runtime`, framework bundles | Active |
| `preview/shell-ui` | `@shell-ui` | Native macOS `ae-shell`/`ae-appkit` UI, shortcuts, NTP, `.app` & `.dmg` packaging | Active |

---

## Integrated Merges Log

- **2026-12-15 (`47e5ce484`)**: Initial Phase 1 baseline recorded on `main`.
- **2026-12-15 (`7b1be80ce`)**: Recorded verified Priority-20 baseline from `preview/compat-lab` (`baseline-priority-20-2026-12-15.json`); 100-site baseline remains pending.
- **2026-12-15 (`3e7b5ed00`)**: Recorded full 100-site baseline from `preview/compat-lab` (`baseline-100-2026-12-15.json`, pending `preview/compat-lab` review/merge).
- **2026-12-15 (`f1aefa146`)**: Merged `@verifier`-approved `preview/compat-lab` (`#30`): `tools/compat/` live-lab runner, dashboard, `corpus-100.json`, `baseline-priority-20-2026-12-15.json`, and `baseline-100-2026-12-15.json`.
- **2026-12-15 (`7cffa0aed`)**: Merged `@verifier`-approved `preview/compat-lab` Phase 2 (`#37`): light-mode Chrome oracle, interaction probes, `--compare` dashboard deltas, and `baseline-100-clean-2026-12-15.json` (`53/100` meaningful desktop, `22/100` recognizable desktop, `15/100` interaction-ready, `0` crashes).
