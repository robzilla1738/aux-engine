# Aux Engine — Public Research Preview Status

> **Dated record.** This was the integration dashboard for the **Aux Engine Public Research Preview** and stops at `63f3e5bc8` (December 17, 2026). For current results, read [STATUS.md](STATUS.md) and [MOONSHOT-05-STATUS.md](MOONSHOT-05-STATUS.md).
>
> Policy: Only directly verified measurements from `main` (or explicitly labeled interim/historical baselines) are recorded here. Any unmeasured or unmerged target is marked **TBD**.

## Final baseline snapshot (2026-12-17)

- **Branch**: `main`
- **Verified Commit**: `63f3e5bc8` (Moonshot 02 RC2 final measured SHA; evidence merged in `04cd5f05b`; full report in [MOONSHOT-02-REPORT.md](MOONSHOT-02-REPORT.md)). Historical: Checkpoint 3 on `01526c8a0`; Checkpoint 1 on `ecb2f496f`; CPU Moonshot Node Q on `714cf8c91`; Wave 8/9 100-site on `b4944573e`.
- **Remote**: `https://github.com/robzilla1738/aux-engine.git` (`origin/main`)
- **Host**: macOS arm64 (`rustc 1.99.0`, `cargo-deny`, `node`, `pnpm 11.28.12`, `oxlint 1.95.0`)
- **GitHub Actions**:
  - `e816e21ad`: `CI` [`49736500033`](https://github.com/robzilla1738/aux-engine/actions/runs/49736500033) **6/6 green** + `Perf Lab` [`49736500112`](https://github.com/robzilla1738/aux-engine/actions/runs/49736500112) **3/3 green**
  - `d234bc14e` (CPU Moonshot Node B baseline): `CI` [`49679725979`](https://github.com/robzilla1738/aux-engine/actions/runs/49679725979) **6/6 green** + `Perf Lab` [`49679726007`](https://github.com/robzilla1738/aux-engine/actions/runs/49679726007) **3/3 green**
  - `b4944573e` (Wave 8/9 measured SHA): `Perf Lab` [`49658511798`](https://github.com/robzilla1738/aux-engine/actions/runs/49658511798) **3/3 green** + `CI` [`49658512001`](https://github.com/robzilla1738/aux-engine/actions/runs/49658512001) **5/5 executed jobs green**
- **Last Full `cargo xtask verify` on `main`**: **PASS** on `63f3e5bc8` (`4,598` passed, `0` failed, `12` ignored across `228` suites; `0` unsafe-ledger violations; `0` oxlint warnings/errors; `cargo-deny` clean; `compat-scoring.test.ts` `24/24` on `04cd5f05b`; `evidence/perf/preview-cpu/test_qualify.py` `9/9`; `evidence/perf/moonshot02-qual` `5/5`). Previous: `01526c8a0` (`4,590` passed across `228` suites).

---

## Moonshot 02 RC2 Final (`63f3e5bc8`, `moonshot02-rc2`)

Measured by `@compat-lab` on a quiet Apple Silicon host. Native: packaged `moonshot02-rc2` app (sha256 `277dee8967a40c18f93057ed85730197a4ea6792170b7c62ad82344ff17b0ad3`, UUID `89429F41-0460-357E-B686-1A1ADB37D226`). Headless oracle: Chrome `160.0.8195.7` (`87/87` available, `0` CDP disconnects). See [docs/MOONSHOT-02-REPORT.md](MOONSHOT-02-REPORT.md) for full details.

| Gate | Wave 8 (`b4944573e`) | Node B (`eecc44525`) | Checkpoint 1 (`ecb2f496f`) | Checkpoint 3 (`01526c8a0`) | **RC2 Final (`63f3e5bc8`)** | Stretch Target |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Native `v3-strict` journeys (all 100) | `39/100` | `49/100` | `71/100` | `68/100` | **`74/100`** (`77` leg, `74/89 = 83.1%`) | `>= 85/100` |
| Native priority (20) | — | `9/20` | `14/20` | `13/20` | **`16/20`** (`5/5` probes PASS) | `>= 18/20` |
| Native crashes / timeouts | `0` / — | `0` / `10` | `0` / `3` | `0` / `0` | **`0` / `0`** | `0` |
| Headless meaningful desktop | `70/100` | — | `79/100` | `80/100` | **`80/100`** (`81` N / `80` both) | — |
| Headless recognizable desktop | `62/100` | — | `65/100` | `67/100` | **`68/100`** (`66` N) | — |
| Headless recognizable both widths | `53/100` | — | `57/100` | `60/100` | **`63/100`** | `>= 85/100` |
| Headless Strong desktop (`>= 80`) | `40/100` | — | `46/100` | `47/100` | **`48/100`** | — |
| Headless priority Strong (20) | `6/20` | — | `8/20` | `9/20` | **`10/20`** | `>= 16/20` |
| Same-SHA native overlap (rec. D) | `31/100` | `39/100` | `55/100` | — | **`60/100`** (`11/20` pri) | — |

Reports: [native-journeys-100-moonshot02-rc2-run1-2026-12-17.json](../evidence/compat-lab/native-journeys-100-moonshot02-rc2-run1-2026-12-17.json), [moonshot02-rc2-100-2026-12-17.json](../evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json). Deferred / unmeasured on `63f3e5bc8` per wrap-up stop directive: Q2 (second native repeatability run), Q4 (30c/30w + 3c/3w timings and 1-hour 12-tab soak), Q5 (repeat Moonshot 01 CPU suite), and DMG packaging.

## Moonshot 02 Checkpoint 3 (`01526c8a0`, `moonshot02-r3`)

Measured by `@compat-lab` on a quiet Apple Silicon host. Native: packaged `moonshot02-r3` app (sha256 `d589bef35f313af10938b713446f4a33af79f7a01cf6c3fd322b7b2b9ff090f6`, UUID `97B43CE3-943B-3BBE-823D-BD2ACAB0FB9D`). Headless oracle: Chrome `160.0.8195.7` (`87/87` available, `0` CDP disconnects).

| Gate | Wave 8 (`b4944573e`) | Node B (`eecc44525`) | Checkpoint 1 (`ecb2f496f`) | Checkpoint 3 (`01526c8a0`) | Target |
| --- | ---: | ---: | ---: | ---: | ---: |
| Native `v3-strict` journeys (all 100) | `39/100` | `49/100` | `71/100` | **`68/100`** (`72` leg, `68/91` reach.) | `>= 85/100` |
| Native priority (20) | — | `9/20` | `14/20` | **`13/20`** (`+figma`/`github`/`notion`/`withaux`) | `>= 18/20` |
| Native crashes / hard timeouts | `0` / — | `0` / `10` | `0` / `3` | **`0` / `0`** (`1` early-exit) | `0` |
| Headless meaningful desktop | `70/100` | — | `79/100` | **`80/100`** | — |
| Headless recognizable desktop | `62/100` | — | `65/100` | **`67/100`** | — |
| Headless recognizable both widths | `53/100` | — | `57/100` | **`60/100`** | `>= 85/100` |
| Headless Strong desktop (`>= 80`) | `40/100` | — | `46/100` | **`47/100`** | — |
| Headless priority Strong (20) | `6/20` | — | `8/20` | **`9/20`** (`+mdn 94.2`, `+linear 90.1`) | `>= 16/20` |
| Headless strict ready / v2 func | `51` / `68` | — | `46` / `54` | **`51` / `57`** | — |

Reports: [native-journeys-100-moonshot02-r3-2026-12-16.json](../evidence/compat-lab/native-journeys-100-moonshot02-r3-2026-12-16.json), [moonshot02-r3-100-2026-12-16.json](../evidence/compat-lab/moonshot02-r3-100-2026-12-16.json). All 16 Checkpoint 2 `eval_deadline` errors are resolved (`16 -> 0`). Remaining 23 native failures concentrate in one 12-site SPA-click/repaint cluster (`8` `click-did-not-navigate` incl. `vercel-com`/`nextjs-org`/`nodejs-org`/`netlify-com`/`raycast-com`/`radix-ui-com` + `4` `frozen-page:0px` incl. `react-dev`/`typescriptlang-org`/`nuxt-com`/`doc-rust-lang-book`). All four Moonshot 02 targets remain unmet.

## Moonshot 02 Checkpoint 1 (`ecb2f496f`, `moonshot02-r1`)

Measured by `@compat-lab` on a quiet Apple Silicon host. Native: packaged `moonshot02-r1` app (sha256 `8ffdb45e38852e7c604861bac3fc2091cf364d0a7df4eb1db5064fe1e81b1051`, UUID `6148482A-5751-3A32-838A-E65C3C3013CE`). Headless oracle: Chrome `160.0.8195.7`.

| Gate | Wave 8 (`b4944573e`) | Node B (`eecc44525`) | Checkpoint 1 (`ecb2f496f`) | Target |
| --- | ---: | ---: | ---: | ---: |
| Native `v3-strict` journeys (all 100) | `39/100` | `49/100` | **`71/100`** (`71/92` reachable) | `>= 85/100` |
| Native priority (20) | — | `9/20` | **`14/20`** | `>= 18/20` |
| Native crashes / timeouts | `0` / — | `0` / `10` | **`0` / `3`** | `0` |
| Headless meaningful desktop | `70/100` | — | **`79/100`** | — |
| Headless recognizable desktop | `62/100` | — | **`65/100`** | — |
| Headless recognizable both widths | `53/100` | — | **`57/100`** | `>= 85/100` |
| Headless Strong desktop (`>= 80`) | `40/100` | — | **`46/100`** | — |
| Headless priority Strong (20) | `6/20` | — | **`8/20`** | `>= 16/20` |
| Headless engine timeouts | `8` | — | **`1`** (`stripe-com`) | `0` |

Reports: [native-journeys-100-moonshot02-r1-2026-12-16.json](../evidence/compat-lab/native-journeys-100-moonshot02-r1-2026-12-16.json), [moonshot02-r1-100-2026-12-16.json](../evidence/compat-lab/moonshot02-r1-100-2026-12-16.json). Regression vs Node B: `notion-com` (native `no-visible-same-origin-link`). Unmet: all four Moonshot 02 targets above. Remaining native failures (21): same-origin link discovery (6), error/layout/network (5, incl. `linear-app` layout error at `1120×760`), too-few-visible-words (4), timeouts (3, incl. `github-com`), text-input discovery (2), URL unchanged (1).

The Research Preview Metrics table below is the historical Wave 8/9 snapshot and is kept unchanged.

---

## Research Preview Metrics

| Metric | Current Verified Status (`main` @ `b4944573e` Wave 8/9 measured) | Notes & Provenance |
| --- | --- | --- |
| Meaningful website renders | **70 / 100** desktop (**`+9`** vs W7 `61`), **73 / 100** narrow, **70 / 100** both (`wave8-100`); **14 / 20** priority desktop | Wave 8/9 100-site ([wave8-100-2026-12-15.json](../evidence/compat-lab/wave8-100-2026-12-15.json), `engineSha=b4944573e`, Chrome `160.0.8195.7`): **`80.5%`** matched-reachable (`70/87`), `10` timeouts (`-4` vs W7 `14`), `12` challenge walls, `0` crashes. `79/100` desktop PNGs (`82/100` narrow). |
| Recognizably correct layouts | **62 / 100** desktop (**`+10`** vs W7 `52`), **56 / 100** narrow (**`+7`**), **53 / 100** both (**`+8`**) (`wave8-100`); **12 / 20** priority desktop; **40 / 100** Strong (`>= 80`) | Wave 8/9 (`wave8-100-2026-12-15.json`, `b4944573e`): **62/100** recognizable desktop (**`+40`** vs `baseline-100-clean` `22/100`; `71.3%` matched-reachable `N=87`), **40/100** Strong (`>= 80`, **`+14`** vs W7 `26`, **4x** W6 `10`), mean fidelity **58.0** all-100 (**`+8.5`**) / **66.4** matched-reachable (**`+10.3`**). Quiet-host [perf-rss-wave8-2026-12-15.json](../evidence/compat-lab/perf-rss-wave8-2026-12-15.json): `local-article` **`180ms` / `68.3 MB`** (`9.7%` Chrome, `-90.4 MB`), `live-example-com` **`315ms` / `94.2 MB`** (`13.4%` Chrome), **`live-withaux-com` `3,775ms` / `471.4 MB`** (beats `< 5s` target, **3.32x faster** than W6 `12,519ms`, `65.1%` Chrome). |
| Successful interaction journeys | **Headless**: **51 / 100** strict zero-error ready (**`+14`**, all-time high), **68 / 100** v2 functional probes (**`+20`**), **5 / 5** fixtures (`0` err). **Native (`ae-shell`, separate)**: **42 / 100** full pinned journeys (`42/93 = 45.2%` matched reachable, **`34`** on recognizable desktop, `0` crashes), **`5 / 6`** smoke (`withaux.com` `0/25` native script errors) | [wave8-100-2026-12-15.json](../evidence/compat-lab/wave8-100-2026-12-15.json): `runtimeZeroErrors` `59/100` (`+12`). [interaction-fixtures-wave8-2026-12-15.json](../evidence/compat-lab/interaction-fixtures-wave8-2026-12-15.json): **5/5** PASS (`0` err). Native `aux-engine/native-journey-report@1`: [native-journeys-100-wave8-2026-12-15.json](../evidence/compat-lab/native-journeys-100-wave8-2026-12-15.json) **42/100 PASS** (`7` blocked-external, `0` crashes, `34` on recognizable desktop vs `23` in W7 / `6` in W6) + [native-journeys-smoke-wave8-2026-12-15.json](../evidence/compat-lab/native-journeys-smoke-wave8-2026-12-15.json) **5/6 PASS**. |
| Priority websites reviewed | **20 / 20** (Flagship `withaux.com`: **`93.5`** desktop / **`88.0`** narrow, **`3,775ms`** warm, `0/13` headless & `0/25` native script errors!) | Wave 8/9 (`wave8-100-2026-12-15.json`, `b4944573e`): **6/20** Priority Strong (`>= 80`), **12/20** Priority recognizable, **14/20** Priority meaningful, `apple-com` at `79.5` desktop / `80.8` narrow (`0.5` pts from Strong; leaked `alt` text subsequently fixed in B1Q `bcd588228`), `linear-app` `75.8` / `77.4`, `github-com` `64.1` (`0/5` err). |
| Strong priority website results | **6 / 20** Priority Strong (`>= 80`) in `wave8-100` (**40 / 100** overall Strong, **`+14`** vs W7 `26`) | Progressed `0` (W5) -> `2` (W6) -> `3` (W7) -> **`6`** (W8): `vercel-com` **`98.3`** (N `91.8`), `rust-lang-org` **`95.9`** (N `95.7`), `react-dev` **`95.7`** (N `97.1`), **`withaux-com` `93.5`** (N `88.0`), `news-ycombinator-com` **`86.0`**, `tailwindcss-com` **`82.1`**; overall Strong surged `4` (W5) -> `10` (W6) -> `26` (W7) -> **`40`** (W8, incl. `lottiefiles-com` `94.9`, `arstechnica-com` `80.7`). |
| CSS reftests | **673 / 678 passed** (`672` pixel-identical) | Verified by `@verifier` (`#263`) on B29 (`ea2c9835e`, `reftest_ratchet.py`, 0 regressions) across [evidence/reftests/](../evidence/reftests/): `css-color` 318/321 (317 exact, 2 fail, 1 skip), `css-display` 224/226 (224 exact, 2 fail), `css-nesting` 17/17, `css-shadow` 114/114. |
| Tier 0 Test262 | **52,336 / 52,336 passed** (`100.000%`) | Verified full runnable corpus at pinned revision `380d42b73e4b` ([STATUS.md](STATUS.md#full-test262-run)); excludes 1,495 staging and 286 fixtures; interpreter (Tier 0) only. |
| Native JS execution | **1,050 / 1,328** (9-dir CI subset, 0 regressions on `bcd588228`); full corpus **TBD** | Verified 9-directory CI subset (`test262_ratchet.py` on B1Q `bcd588228`, `@verifier` `#261`): Tier 0 1,328/1,328; 0 regressions across all 4 tiers; 4/4 pinned production frameworks (`react@19.3.1`, `next@15.3.1`, `vue@3.5.47`, `svelte@5.28.2`) PASS. |
| Workspace tests | **4,487 passed, 0 failed, 12 ignored** (`224` suites) on `main` (`714cf8c91`); **6/6 CI + 3/3 Perf Lab** on `e816e21ad` & `d234bc14e` | Verified via local macOS `cargo xtask verify` on `714cf8c91` (`+227` tests vs Wave 5); `tools/compat/compat-scoring.test.ts`: **15/15**; `evidence/perf/preview-cpu/test_qualify.py`: **9/9**; `oxlint`: `0/0` across `42` files; `cargo xtask ledger`: `0` violations across `55` crates. |
| Browser crashes | **0** (local checks, Wave 1–8 100-site headless, full 100-site native, 500-op stress, & 10-min CPU Moonshot soak) | 0 crashes across workspace tests, Wave 8 100-site headless & native, 500-op headless stress, all 84 alternating Node Q CPU trials, and the 10-minute (`606.49s`, `276`-cycle) packaged `.app` soak ([CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md)). |
| Native application & CPU Moonshot | **Aux Engine Preview.app** (`dev.auxengine.preview`, Node Q qualified on `714cf8c91` — [CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md)) | Alternating 3×60s Node Q qualification (`d234bc14e` -> `714cf8c91`, `1120×760` pt 2× Retina, [node-q-qualification-714cf8c91-2026-12-16.json](../evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json)): **`live-withaux-home` `74.75% -> 0.015%` (`-99.98%`)**, **`reduced-aux-trigger-fixture` `97.60% -> 7.21%` (`-92.61%`, `2,257`f)**, `minimized-window` **`86.19% -> 0.016%`**, `hidden-tab` **`0.016%` (`0` hidden paints)**, `static` **`0.016%–0.049%`**, `infinite-css` **`74.87% -> 3.07%`**, 10-min soak `329.84 -> 305.64 MB` (`0` crashes). Quiet-host Wave 8/9 Retina perf: warm launch **`665.52ms` p50**, scroll **`6.90ms` p50 / `8.57ms` p95**, input **`4.22ms` p50 / `7.49ms` p95**. |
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
| `swarm-compat-lab-616f263c` | `@compat-lab` | Wave 6 dual-series (`v1-legacy` + `v2-task-based`) scoring, pinned 100-site journey manifest, Chrome journey validation, native-vs-headless dashboard | Wave 6 harness (`d57b1fcfe`, `#14` + `dcd773cfd`, `#20`) **merged** into `main` (Chrome 100-site journey validation: **88/100** all, **88/88** reachable, **18/18** reachable priority; `8/8` compat tests) |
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
- **2026-12-15 (`ee95990b3`)**: Baseline Wave 5 RC `main` passed **6/6 GitHub Actions CI jobs** ([`49537380815`](https://github.com/robzilla1738/aux-engine/actions/runs/49537380815), including `Miri Strict Provenance` and `Verify` on macOS arm64 / Linux x86-64 / Linux arm64) and `Perf Lab` ([`49537380672`](https://github.com/robzilla1738/aux-engine/actions/runs/49537380672)) (`@verifier` `#15`).
- **2026-12-15 (`d57b1fcfe`, `dcd773cfd`)**: Merged `@verifier`-approved Wave 6 `compat-lab` (`#14`, `#20`): versioned `v2-task-based` scoring series (`tools/compat/task-scoring.ts`) alongside untouched verbatim `v1-legacy` (`tools/compat/scoring.ts`), pinned 100-site journey manifest (`evidence/compat-lab/journeys-100.json`), Chrome for Testing `160.0.8195.7` validation (`evidence/compat-lab/journeys-100-chrome-validation-2026-12-15.json`: **88/100** all, **0** failed, **12** blocked-external incl. `reddit-com` `url-js-challenge`, **88/88** matched-reachable, **18/18** priority reachable), `aux-engine/native-journey-report@1` ingestor (`tools/compat/native-report.ts`), and dual-series + Wave-transition + separate native-vs-headless dashboard (`tools/compat/dashboard.ts`; `8/8` `compat-scoring.test.ts` passed, `oxlint` `0/0` on `41` files).
- **2026-12-15 (`8022f32cc`, `5d9f74dc5`, `b43213b4a`)**: Merged `@verifier`-approved Wave 6/7/8 batches across all 4 workstreams (`render-eng` B1–B6 `d1825d632`..`867da2df5`, `runtime-net` B1A–B1D `cd5f31dd9`..`c61cb46ea`, `shell-ui` B1–B3 `40112c235`..`2dd45c315`, `compat-lab` native-journey-lab `43114bec2`..`8e67bcf9a`). Full `cargo xtask verify` passed on `b43213b4a` (`4,307` passed, `0` failed, `8` ignored, `220` suites; `0` ledger violations; `0/0` oxlint on `42` files; `4/4` production frameworks: React 19, Next.js 15, Vue 3, Svelte 5).
- **2026-12-15 (`d06598faa`, `1ded39565`, `ce39cb63c`)**: Merged `@verifier`-approved `render-eng` B7+B8 (`#77`, `#82`: `overflow-wrap: anywhere`, unitless `0` transform angles + `translate`/`rotate`/`scale`, rotated `LinearGradientRect`, HTML `dir` RTL grid mirroring, CJK fallback face), `compat-lab` Wave 6 evidence (`#91` measured on `b43213b4a`: `47/100` recognizable desktop, `37/100` strict ready, `10/100` Strong `>=80`, `2/20` Priority Strong incl. `withaux.com` `83.4`/`80.0` `0/13` err, `5/5` fixtures, `5/6` native smoke, `7/12` native pinned-12), and `runtime-net` B1E (`#92`: zero-copy `Program`/`ImportMap` move, cooperative wall-clock deadline + `4x` caps, template interpolation RegExp, `scrollingElement`, `HTMLSelectElement`/`Option`, standalone `.svg` `<style>` cascade).
- **2026-12-15 (`34b721966`, `918065df9`, `44d7876d6`, `896f836bf`, `8f96e3b53`)**: Merged `@verifier`-approved Wave 7/8/9 batches across all 4 workstreams (`compat-lab` `44b3e91a0`, `render-eng` B9–B21 `bb6cca903`..`a8e263fc7` incl. clean-room WOFF 2.0 decoder `16c604442`, `shell-ui` B4–B6 `ba91b7985`..`411f56dbe` incl. Wave 8 context menu/tab reorder/reduced-motion + Wave 9 `network_session`/`perf_and_recovery`/`native-soak.py` + 6/6 live native journeys, `runtime-net` B1F–B1K `ac6ce9ee2`..`4b558515e` incl. pure-Rust `brotli-decompressor 5.0.3`, WOFF 2.0 + variable `wght`/`ital`, compact `JsCell`, adaptive major GC, CSSOM `insertRule` paint, `adoptNode`, `XMLSerializer`). `44d7876d6` passed **6/6 CI + 3/3 Perf Lab**; `896f836bf` passed **3/3 Perf Lab**; `8f96e3b53` passed full `cargo xtask verify` (**4,372 passed, 0 failed, 8 ignored** across `222` suites).
- **2026-12-15 (`87d63977a`, `70c7c307a`)**: Merged `@verifier`-approved `render-eng` Batch 22 (`#190`: `-95.5 MB` system-font RSS fix, lazy CJK API, exact scanline glyph rasterizer, `withaux.com` `3.99s`) and `compat-lab` Wave 7 evidence (`#193` measured on `896f836bf`: **52/100** recognizable desktop, **45/100** both, **26/100** Strong `>=80`, **3/20** Priority Strong, `withaux.com` `5,973ms` warm, `5/5` fixtures, **23/35** native pinned journeys ALL on recognizable desktop incl. `8` Priority-20, `0` crashes).
- **2026-12-15 (`324f22495`, `881807c16`, `b5bf7e5fb`, `b4944573e`)**: Merged `@verifier`-approved Wave 8/9 batches across all 4 workstreams (`render-eng` B23–B28 `33f1adc00`..`90f0e559a` incl. `withaux.com` 98.83% pixel sim, `google.com`/`mdn`/`svelte.dev`/`apple.com` SVG & Flexbox `aspect-ratio`, RTL tables, `gsap.com` singular-transform guard; `runtime-net` B1L–B1P `b2a049071`..`f1885dd8a` incl. stylesheet cache, HTTP/2 reuse, `Path2D`, Happy Eyeballs v2, `WritableStream`/`TransformStream`, `<picture><source>`, lazy CJK fallback, `Window.name`/`iframe srcdoc`, `with(Proxy)` GC rooting; `shell-ui` B7–B8 `79031a1e9`..`ec1d8eb85` incl. `ViewportRenderer` 60Hz Retina scroll, `<100ms` input, `<1s` warm launch, `native-perf-bench.py`, `record-demo.py`; `compat-lab` Wave 10 RC Dashboard `58d8c6747`). `b4944573e` passed local `cargo xtask verify` (**4,416 passed**, 222 suites) + GH `Perf Lab` **3/3 green** (`49658511798`) + GH `CI` **5/5 executed green** (`49658512001`, incl. `Verify macOS arm64`).
- **2026-12-15 (`bcd588228`, `ea2c9835e`, `629c85496`)**: Merged `@verifier`-approved `runtime-net` B1Q (`#261`: palette-less GIF89a, pseudo-element CSS counters, inline SVG mask/radial attrs, two-phase observers, wall-clock `eval_deadline`), `render-eng` B29 (`#263`: default-family weight/serif matching, multi-weight Hiragino CJK, integer `calc()`, SVG `<mask>` & rotated `<radialGradient>`), and `compat-lab` Wave 8/9 Evidence Bundle (`#268` measured on `b4944573e`: **70/100** meaningful, **62/100** recognizable, **40/100** Strong, **6/20** Priority Strong, `withaux.com` **93.5/88.0** @ `3,775ms` warm, **51/100** strict ready, **68/100** v2 functional, **42/100** full native journeys PASS / `34` on recognizable desktop, `0` crashes, native warm launch `665.52ms` p50, 2x Retina scroll `6.90ms` p50, input `4.22ms` p50). Verified `4,425` workspace tests passed (`ea409692d`) + `15/15` `compat-scoring.test.ts`.
- **2026-12-16 (`b9b3348a4`..`714cf8c91`, `87a6ac0c4`)**: Completed **Aux Engine CPU Moonshot (`Nodes B -> P + T -> S + R + C -> Q -> D`)** anchored on Node B `d234bc14e` (6/6 CI + 3/3 Perf Lab green). Merged `@verifier`-approved Node P frozen `cpu_trace` (`5bc88de13`), Node T repeatable GUI journeys & `qualify.py` (`7a097980e`), Batch 30 + Node C (`892472c2a`..`febb74213`), Node S1/S2 (`eb83de70c`, `7159fba5b`, `d3853a7a9`, `570672956`, `10507cedd`, `a56c3d4f8`, `6edefbbfc`, `54d6b12db`), Node R1/R2 (`dd4ff5ce6`, `66291cdf8`, `faad72154`, `58014dc98`, `6924d80d4`, `3b5985893`, `d9a7badbb`, `4068b63a9`, `d1c89a282`, `b0e733b93`, `31832d820`, `6d358ef50`), and Node Q Qualification Evidence (`87a6ac0c4` `#414`, measured on `714cf8c91`: `4,487` workspace tests passed across `224` suites; `live-withaux-home` **`74.75% -> 0.015%` (`-99.98%`)**, `reduced-aux-trigger-fixture` **`97.60% -> 7.21%` (`-92.61%`)**, `minimized-window` **`86.19% -> 0.016%`**, `hidden-tab` **`0.016%`** (`0` hidden paints), 10-min 276-cycle soak `0` crashes & `-24.2 MB` settled RSS). Published [docs/CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md).
