# Aux Engine — Moonshot 02 Report (macOS Daily Browser Push)

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

> Target platform: **Apple Silicon macOS (`arm64`)**.
>
> Verified final engine commit: **`63f3e5bc8283b8e5c60413a01ddf710440bf290f`** (`63f3e5bc8`, `origin/main`).
>
> Evidence commit: **`04cd5f05b6600bcf43bc0a4613da014a0d1d7b71`** (`04cd5f05b`, zero Rust diffs vs `63f3e5bc8`).

---

## 1. Executive Summary

Moonshot 02 focused exclusively on making the standalone Apple Silicon macOS `Aux Engine Preview.app` genuinely usable across the live web while preserving Aux Engine's clean-room architecture, tiered Rust safety ledger, and CPU Moonshot 01 efficiency gains.

Across nine integration batches from Node B (`eecc44525`) to RC2 (`63f3e5bc8`), Aux Engine recorded **all-time highs on every measured 100-site compatibility gate** with **zero crashes and zero timeouts** on the stricter `v3-strict` native journey harness:

| Gate / Metric | Wave 8 (`b4944573e`) | Node B (`eecc44525`) | Checkpoint 1 (`ecb2f496f`) | Checkpoint 3 (`01526c8a0`) | **RC2 Final (`63f3e5bc8`)** | Delta vs Baseline |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Native `v3-strict` (All 100)** | `39/100` (`42` leg) | `49/100` (`50` leg) | `71/100` (`71` leg) | `68/100` (`72` leg) | **`74/100`** (`77` leg) | **`+25` vs Node B / `+35` vs W8** |
| **Native `v3-strict` Reachable** | `39/93` (`41.9%`) | `49/92` (`53.3%`) | `71/92` (`77.2%`) | `68/91` (`74.7%`) | **`74/89` (`83.1%`)** | **`+29.8 pp` vs Node B** |
| **Native `v3-strict` Priority (20)** | — | `9/20` | `14/20` | `13/20` | **`16/20`** | **`+7` Priority** |
| **Native Crashes / Timeouts** | `0` / — | `0` / `10` | `0` / `3` | `0` / `0` | **`0` / `0`** | **`-10` timeouts** |
| **Headless Meaningful Desktop** | `70/100` | — | `79/100` | `80/100` | **`80/100`** (`81` N / `80` both) | **`+10` vs W8** |
| **Headless Recognizable Desktop** | `62/100` | — | `65/100` | `67/100` | **`68/100`** (`66` N) | **`+6` vs W8** |
| **Headless Recognizable Both Widths** | `53/100` | — | `57/100` | `60/100` | **`63/100`** | **`+10` vs W8** |
| **Headless Strong Desktop (`>= 80`)** | `40/100` | — | `46/100` | `47/100` | **`48/100`** | **`+8` vs W8** |
| **Headless Priority Strong (20)** | `6/20` | — | `8/20` | `9/20` | **`10/20`** | **`+4` Priority Strong** |
| **Headless Mean Fidelity (All / Reach.)** | `58.0` / `66.4` | — | — | — | **`66.0` / `75.0`** (`68.4` pri) | **`+8.0` / `+8.6`** |
| **Same-SHA Overlap (Native on Rec. D)** | `31/100` (`5` pri) | `39/100` (`7` pri) | `55/100` (`11` pri) | — | **`60/100` (`11/20` pri)** | **`+21` vs Node B** |

### Five Historical Probes (`63f3e5bc8`, ALL 5/5 PASS Native Strict + Recognizable Headless)

| Probe | Native `v3-strict` | Headless Desktop / Narrow | Notes |
| --- | --- | ---: | --- |
| `withaux.com` | **PASS** (`21/21`, `25.5s`, `0` script errors, `4,061` words) | **`92.7` / `87.0`** (Strong) | Flagship site; `diff=58.69%` across click + Back |
| `apple.com` | **PASS** (`21/21`, `38.6s`, `1,497` words) | **`81.3` / `83.3`** (Strong) | Full native macOS SF Pro / system-ui typography |
| `stripe.com` | **PASS** (`21/21`, `58.5s`, `2,005` words) | **`74.3` / `91.0`** (Rec. D / Strong N) | Batch 9 fixed `format("woff2-variations")` Söhne font, `36ch` hero wrap, & 138-module hydration |
| `vercel.com` | **PASS** (`21/21`, `34.6s`, `1,321` words) | **`98.2` / `91.4`** (Strong) | Batch 9 fixed Next.js App Router SPA click + `PendingLocationNavigation` |
| `tailwindcss.com` | **PASS** (`21/21`, `12.1s`, `1,132` words) | **`82.1` / `92.2`** (Strong) | Fixed `dropped_out_of_flow` `14 -> 0` and Tailwind v4 `calc()` `line-height` |

---

## 2. Verification & Binary Provenance (`63f3e5bc8`)

- **Workspace Verification (`AUX_CLIPBOARD_ISOLATED=1 cargo xtask verify` on macOS arm64, `rustc 1.99.0`)**:
  - **PASS** (`EXIT 0`): **4,598 passed, 0 failed, 12 ignored** across **228 suites**.
  - **Unsafe Ledger & Anti-Slop Audit (`cargo xtask ledger`)**: **0 violations** across all 55 crates (zero new `unsafe` blocks added across all 9 batches; `ae-gc` stays `18/18`, `ae-text` `26/26`, `ae-appkit` `29/29`, `ae-js-vm` `1/1`, `ae-wasm` `1/1`, `ae-sandbox` `10/10`, all Tier 0 crates `0/0`).
  - **Lint & Exclusions**: `oxlint` `0` warnings / `0` errors across `42` files; `cargo-deny` clean; WPT exclusions clean.
  - **Harness & Qualification Unit Suites**: `tools/compat/compat-scoring.test.ts` **24/24 PASS** (`04cd5f05b`), `evidence/perf/preview-cpu/test_qualify.py` **9/9 PASS**, `evidence/perf/moonshot02-qual` **5/5 PASS**.
  - **WPT CSS 4-Suite Ratchet**: **673/678 — 0 regressions** (`css-color` 318/321, `css-display` 224/226, `css-nesting` 17/17, `css-shadow` 114/114).
  - **Test262 9-Dir CI Ratchet (`--tier all`)**: **1,328 cases across 4 tiers — 0 regressions**.
- **Measured `moonshot02-rc2` Packaged App Provenance**:
  - **Bundle ID**: `dev.auxengine.preview` (ad-hoc signed `arm64`, `codesign --verify --deep --strict` PASS; not notarized, not distributed)
  - **`Aux Engine Preview` SHA-256**: `277dee8967a40c18f93057ed85730197a4ea6792170b7c62ad82344ff17b0ad3`
  - **`Aux Engine Preview` Mach-O UUID**: `89429F41-0460-357E-B686-1A1ADB37D226`
  - **`ae-renderer` SHA-256**: `10d9e7d6c493baaf1c71c4bdecb34fb819bd5db6d85bc0a70973b7a140215f94`
  - **`ae-renderer` Mach-O UUID**: `FEF3F220-2AF5-3519-9FBF-E84E2D5E0852`
  - **`Cargo.lock` SHA-256**: `0b2caff9959cdb075230d6585d2b7e9559e0f8d103616f19ad50895badc5a897`
  - **Oracle**: Chrome for Testing `160.0.8195.7` (`87/87` reachable, `0` CDP disconnects with single-flight auto-recovery).
- **Evidence Reports**:
  - [native-journeys-100-moonshot02-rc2-run1-2026-12-17.json](../evidence/compat-lab/native-journeys-100-moonshot02-rc2-run1-2026-12-17.json) (`aux-engine/native-journey-report@2`)
  - [moonshot02-rc2-100-2026-12-17.json](../evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json) (`aux-engine/compat-lab-report@1`)

---

## 3. Major Engineering Landings (Batches 1–9)

1. **Non-Blocking Progressive Navigation & Live Native Shell (`ae-shell`, `ae-shell-headless`)**:
   - `ProgressiveNavigation` (`Phase 1` critical HTML/CSS/scripts -> `CriticalReady` immediate interactive paint -> `Phase 2` off-thread image decode & late subresource invalidation via `LiveRenderCache::invalidate_for_resource_arrival`, dropping cleanly to `0%` idle CPU on `AllComplete`).
   - `NavigationCoordinator` single-winner navigation cancellation, typed `ClientError`/`NetworkError`/`NavigationFailure` surfaces, preserved session history, and non-idempotent POST retry consent.
   - Live `ShellDocumentView` backed by real tab viewport dimensions, cached Phase-1 external CSS, and fast style-only (`resolve_live_document_styles`) / layout-only (`layout_live_document`) paths.
   - `DeadKeyComposer` macOS IME composition (0 new `unsafe`), `AUX_CLIPBOARD_ISOLATED`, pointer drag selection, `:hover`, dynamic Tab order, secure password masking, and `PendingLocationNavigation` with strict `http:`/`https:` cross-scheme guards.
   - Redacted opt-in `aux-engine/trace@1` (`AUX_TRACE_JSONL`) observability contract.
2. **Standards Rendering, Geometry & macOS Typography (`ae-css`, `ae-style`, `ae-layout`, `ae-paint`, `ae-text`, `ae-runtime/dom/svg`)**:
   - Unified paint-order `HitTestScene` sharing `PaintPropertyTrees` in CSS 2.2 Appendix E stacking order, nested `overflow: auto|scroll`, and WHATWG DOM §4.2.2 Shadow DOM flat-tree traversal.
   - Native macOS system UI fonts (`SFNS`, `SFNSMono`, `SFNSRounded`, `NewYork`), `-apple-system`/`BlinkMacSystemFont` mapping, variable `wght` axis clamping, legacy `format("*-variations")` normalization, and real `'0'` glyph `ch` unit resolution.
   - CSS Grid 2 §7.3 `grid-template-areas` longest-match tokenization, `grid`/`grid-template`/`grid-column`/`grid-row`/`grid-area` shorthand expansion, negative grid-line clamping, `@property` `<length>` unitless `0` -> `0px` canonicalization, inline/atomic OOF containing blocks, CSS `<number>` math functions (`calc`/`min`/`max`/`clamp`), flex physical `left`/`right` & `safe`/`unsafe`, table cell `vertical-align`, inline box decorations with `box-decoration-break: slice`, CSS multi-filter execution order, `@scope` Bloom + selector-first caching, SVG `<textPath>` & vector `<clipPath>`, `::before`/`::after` style image preloading, and standalone SVG intrinsic sizing.
3. **JS VM, GC, Runtime & Networking (`ae-gc`, `ae-js-bytecode`, `ae-js-vm`, `ae-runtime`, `ae-embed`, `ae-net`)**:
   - `ae-gc` monotonic nursery fast path, targeted minor-GC old-owner forwarding, lazy `ConcurrentCellDirectory`, `MAY_HAVE_DOM_SLOT` skip, `RememberedSet::contains`, and 32 MiB lazily-committed document nursery (`figma.com` `46.12s -> 5.99s` / up to `7.7x` faster).
   - O(1) `Map`/`Set` hash index + per-field write barriers, hybrid dense/sparse `ElementTable`, zero-alloc JS string `strict_eq` (with boxed `String` identity preservation), zero-alloc `TypedArray` indexed fast path, persistent `Realm.regex_cache`, ECMA-262 optional-chain `delete`, O(1) `ComputedStyle` named lookup, zero-alloc DOM selector traversal, and moving-GC rooting fixes across spread/`Object.assign`/Custom Elements.
   - `Embed`/`WebView` `fetch()` host with warm pooled HTTP/2 client, `WebStorage`, post-load dynamic `<script>`/`<link rel="preload|modulepreload">` execution, cooperative event-loop fuel/deadline yielding, `history_go` (`popstate`), `Document.readyState`/`readystatechange`, `HTMLMetaElement`/`HTMLMediaElement`, shadow-including `isConnected`, `Node.baseURI`, `NamedNodeMap[Symbol.iterator]`, and `requestIdleCallback`/`IdleDeadline`.
   - `ae-net` RFC 9113 §6.8 H2 `GOAWAY` fast-fail, `SETTINGS_ENABLE_PUSH = 0`, and RFC 9110/8305 bounded fresh-connection retry on premature EOF with IPv6/IPv4 rotation (`example.com` 21s hang -> `0.13s–0.28s`).
4. **Stricter Verification & Qualification Harnesses (`tools/compat`, `evidence/perf/moonshot02-qual`)**:
   - `v3-strict` (`aux-engine/native-journey-report@2`) dual-scoring native harness with pure-Node PNG pixel-diff validation below the 78pt chrome band and negative test suite catching 6 loopholes (`compat-scoring.test.ts` 24/24).
   - Single-flight Chrome for Testing CDP disconnect auto-recovery in `cdp-oracle.ts`.
   - Local timing & 1-hour 12-tab soak harness in `evidence/perf/moonshot02-qual/`.

---

## 4. Twenty Priority Sites Breakdown (`63f3e5bc8`)

| Site | Native `v3-strict` | Headless D / N | Status Summary |
| --- | --- | ---: | --- |
| `vercel-com` | **PASS** (`34.6s`) | **`98.2` / `91.4`** | Priority Strong + Native PASS |
| `rust-lang-org` | **PASS** (`2.7s`) | **`95.9` / `95.7`** | Priority Strong + Native PASS |
| `react-dev` | FAIL (`frozen-page:0px`, `8.7s`) | **`95.7` / `97.1`** | Priority Strong; SPA route click diff caught by `v3-strict` |
| `developer-mozilla-org` | **PASS** (`18.4s`) | **`94.2` / `73.6`** | Priority Strong (`+22.5` vs R1) + Native PASS |
| `withaux-com` | **PASS** (`25.5s`) | **`92.7` / `87.0`** | Priority Strong + Native PASS (`0` script errors) |
| `linear-app` | **PASS** (`62.1s`) | **`88.7` / `88.4`** | Priority Strong + Native PASS (`diff=90.2%`) |
| `news-ycombinator-com` | **PASS** (`3.6s`) | **`82.6` / `57.3`** | Priority Strong D + Native PASS |
| `github-rust-lang-rust` | **PASS** (`49.7s`) | **`82.5` / `86.9`** | Priority Strong + Native PASS |
| `tailwindcss-com` | **PASS** (`12.1s`) | **`82.1` / `92.2`** | Priority Strong + Native PASS |
| `apple-com` | **PASS** (`38.6s`) | **`81.3` / `83.3`** | Priority Strong + Native PASS |
| `stripe-com` | **PASS** (`58.5s`) | `74.3` / **`91.0`** | Recognizable D / Strong N + Native PASS |
| `github-com` | **PASS** (`58.3s`) | `72.4` / `64.9` | Native PASS (`1,123` words; fixed `115s` freeze) |
| `wikipedia-org` | **PASS** (`5.5s`) | `68.8` / `56.7` | Native PASS (all 4 Wikipedias pass native strict) |
| `notion-com` | FAIL (`frozen-page:0px`, `33.6s`) | `61.2` / `60.8` | Recognizable both widths; `v3-strict` caught `0px` click diff |
| `en-wikipedia-web-browser` | **PASS** (`17.8s`) | `52.2` / `54.5` | Native PASS (`4,101` words, `diff=26.46%`) |
| `google-com` | **PASS** (`15.2s`) | `49.2` / `30.4` | Native PASS (`17/17` search journey) |
| `openai-com` | **PASS** (`32.1s`) | `24.0` / `24.0` | Native PASS (`591` words, `diff=25.33%`) |
| `figma-com` | **PASS** (`31.4s`) | `24.0` / `24.0` | Native PASS (`447` words, `diff=32.40%`) |
| `youtube-com` | FAIL (`3.7s`) | `24.0` / `24.0` | Polymer `<ytd-searchbox>` hydration gap |
| `reddit-com` | FAIL (`0.9s`) | `24.0` / `24.0` | Shreddit CSR / bot-wall shell |

---

## 5. Open Gaps & Explicitly Deferred Gates

1. **Remaining 15 Native Failures (out of 89 reachable; 11 external HTTP 403/401/429 walls)**:
   - `3` `v3-strict` `frozen-page:0px` catches (legacy PASS): `react-dev`, `notion-com`, `supabase-com`.
   - `12` engine/navigation failures: `reddit-com`, `youtube-com`, `info-cern-ch` (TLS), `duckduckgo-com`, `amazon-com`, `netlify-com`, `nextjs-org`, `substack-com`, `radix-ui-com`, `regex101-com`, `framer-com`, `lottiefiles-com`.
2. **Stretch Targets Status**:
   - Measured gains were substantial (`49 -> 74/100` native strict = `83.1%` reachable, `9 -> 16/20` priority native, `53 -> 63/100` recognizable both widths, `6 -> 10/20` priority Strong), while the original stretch targets (`>= 85/100` native, `>= 18/20` priority, `>= 85/100` both widths, `>= 16/20` priority Strong) remain open for follow-up waves.
3. **Explicitly Deferred / Unmeasured on `63f3e5bc8` (per stop directive to wrap up without extra release perf/packaging overhead)**:
   - **Q2**: Second independent 100-site native repeatability run (`run2`).
   - **Q4**: `30` cold / `30` warm local HTTP + `3` cold / `3` warm live responsiveness timings and the 1-hour 12-tab soak (`evidence/perf/moonshot02-qual/qualify.py` is implemented and unit-tested `5/5`, not executed on `63f3e5bc8`).
   - **Q5**: Repeat Moonshot 01 CPU power qualification on `63f3e5bc8` (last full qualification remains `714cf8c91` in [CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md)).
   - **DMG Packaging**: Intentionally deferred (no `.dmg` built or distributed for `63f3e5bc8`).

---

## 6. Building & Launching Locally on Apple Silicon macOS

```bash
# Build signed ad-hoc Aux Engine Preview.app from repo root
./packaging/macos/build-app.sh

# Launch the packaged app
open -a "out/Aux Engine Preview.app" https://withaux.com
```
