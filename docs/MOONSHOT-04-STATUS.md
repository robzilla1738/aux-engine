# Moonshot 04 — running status and dashboard

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

> **Finished record.** This covers work through December 21, 2026. "Current" below
> means at the time of writing. For current results, read [STATUS.md](STATUS.md).

Baseline `main` SHA: `c9ea729c5095e3a9e58a805a8b34b57212eaaa94`
(2026-12-20). Governing plan: [MOONSHOT-04-AGENT-HANDOFF.md](MOONSHOT-04-AGENT-HANDOFF.md).
Baseline evidence: [BASELINE.md](../evidence/moonshot04/BASELINE.md).
Current integrated state: local `main`, pushed to `robzilla1738/aux-engine` as
work lands, latest verified commit recorded below.

This dashboard reports only measured receipts. Unrun gates are listed as
unmeasured, never as met. All counts use whole-suite denominators; a test that
cannot run is a failure in the denominator.

## Gate state at baseline

| Gate | Result | Note |
| --- | --- | --- |
| macOS arm64 `cargo xtask verify` | FAILED (exit 101) at workspace Clippy | `clippy::too_many_arguments` in `crates/ae-runtime/src/dom/hit_test.rs:1075`; log sha256 `5114eeb17a97339e25c00d7de3d594913edc0aac7e32b064b65c40e4eac7b536` |
| Linux x86-64 `cargo xtask verify` | unmeasured at baseline | CI workflow exists; local host is macOS arm64. |
| Linux arm64 `cargo xtask verify` | unmeasured | CI workflow exists; no arm64 runner available here. |
| Full WPT (all standard directories, wptserve + testdriver) | not harnessed end-to-end | Targeted directory slices and DOM/IDL/idlharness receipts only. |
| Full Test262 all four tiers | partial | Tier 0 full-corpus 52,336/52,336; tier-2 full receipt 42,481/52,218 (stale-pre-fix flag); tier-1/tier-3 full-corpus not current. |
| 10,000-site corpus / 300 app journeys | unmeasured | Existing 100-site lab and controlled fixtures are smaller. |
| Pinned perf lab (Speedometer/JetStream/MotionMark vs Chrome) | unmeasured here | Existing perf lab measures local proxies/startup only. |
| Unsafe ledger | 0 violations at baseline | `cargo xtask verify` runs the ratchet; budgets cannot increase. |

## Gate state at current integrated wave

| Gate | Result | Note |
| --- | --- | --- |
| Linux x86-64 `cargo xtask verify` | **EXIT 0 — all gates passed** | Latest run on Boat VM `bx_uuv9a5qv` (Ubuntu 24.04 x86-64, 8 vCPU, 15 GiB, rustc 1.99.0) through `1b9b64926`: **5,035 passed, 0 failed, 13 ignored** across 209 test binaries + 53 doc-test groups (262 result groups). Log sha256 `c816aafa6f0789de8428820df91febd869e8c344724a19ddea14929d0494c889` (`evidence/moonshot04/verify-linux-x86_64-2026-12-21.log`). |
| Linux arm64 `cargo xtask verify` | **CI Verify (Linux arm64) SUCCESS** | GitHub Actions native `ubuntu-24.04-arm` run `50860558887`, job `156981168744` on commit `1b9b64926` passed; earlier run `50845656805` job `156929345385` on `f0f675bd7` passed. Local cross-check evidence also: `cargo check`/Clippy `--target aarch64-unknown-linux-gnu` exit 0 and QEMU `ae-ipc` 7/7 + `ae-ipc-schema` 8/8. |
| Linux x86-64 CI | **CI Verify (Linux x86-64) SUCCESS** | GitHub Actions native `ubuntu-24.04` run `50860558887`, job `156981168478` on `1b9b64926` passed; `Miri Strict Provenance` job `156981168076` passed, as did Linux/macOS oracle jobs (`156981168662`, `156981168374`). Earlier run `50845656805` on `f0f675bd7` also passed. |
| macOS arm64 `cargo xtask verify` | **CI Verify (macOS arm64) SUCCESS** | GitHub Actions native macOS arm64 run `50860558887`, job `156981168689` on commit `1b9b64926` passed (all verify steps including workspace tests and WPT rendering). Local host remains blocked by unreachable `MTLCompilerService` (host launchd/XPC error 141; log `evidence/moonshot04/verify-macos-arm64-host-blocked-2026-12-20.log`), so the native macOS measurement is from GitHub CI. |
| Full WPT (all standard directories, wptserve + testdriver) | **unmeasured** | Targeted CSS shapes/ratchets, IDL harness slices, a11y corpus and DOM runner slices exist; full harness remains open. |
| Full Test262 all four tiers | **not completed** | Existing tier-0 52,336/52,336 and tier-2 42,481/52,218 (stale flag) receipts remain. A new all-tier release run on VM was terminated as too slow after `built-ins/RegExp` unit-cost check (~4.3 s per heavy regex test; no claim made). |
| 10,000-site corpus / 300 app journeys | **unmeasured** | No new site corpus run. |
| Pinned perf lab (Speedometer/JetStream/MotionMark vs Chrome) | **unmeasured** | No new perf-lab run. |
| Unsafe ledger | **0 violations, budgets unchanged** | `ae-audio` Tier 0 attribute restored; no new `unsafe` or ledger budget increase. |

## Integrated results

Baseline lane commits are cherry-picked into `main`; lane branches keep their
own commits. Detailed receipts are in `evidence/moonshot04/`.

### CSS Shapes — complete WPT `css/css-shapes`

- WPT `css-shapes` reftests: **30/245 baseline → 164/245 wave 1 → 245/245
  pass, 0 fail, 0 error, 0 skip**.
- Real `path()`/`shape()` parsing/flattening, `half-border-box`, shape images
  (`url()` bitmaps and linear/repeating-linear gradients) with
  `shape-image-threshold`, `shape-outside`/`shape-margin`, vertical/sideways
  writing-mode shape axes and upright glyph paint, shaped-float wrapping/RTL
  fragmented inline edges, positioned float paint layers, preload-link load
  events, ICC D50→D65 adaptation, and viewport-clipped reftest screenshots.
- Four ratchets: `css-color` **320/321** (1 upstream skip), `css-display`
  **226/226**, `css-nesting` **17/17**, `css-shadow` **114/114**; aggregate
  **677/678 recursive pairs, 676 pixel-identical, 0 fail, 1 skip**.
- Tests: `ae-css/ae-style/ae-layout/ae-codec` 1,303 passed, 0 failed, 1 ignored;
  `ae-paint` 149 passed excluding host-blocked GPU test; headless lib 62;
  reftest runner 27; `golden_pages` 6 pass / 1 ignored; guarding tests added
  for shape masks/thresholds/gradients/axes/line wrapping/RTL edges/paint/
  ICC/preload/viewport clipping.

### Web IDL / DOM / XSLT

- Wave-1 IDL (`da7a11b24`, `c58eef7a8`): 14-file idlharness **1,496/620/39 →
  1,895/221/39**; `html/dom/idlharness` **1,102/1,785/1 → 1,501/1,386/1**.
- Wave-2 API (`d269c75b0`, `8815e7594`, `644e57857`, `e6d81baf1`, `1d6184679`):
  XPath 1.0 evaluator/DOM XPath interfaces, constraint validation/ValidityState,
  event-handler attributes and interface method enumerability, token-list and
  reflected attributes. Fresh idlharness:
  - 14-file selection **1,895/221/39 → 1,955/161/39** (+60);
  - `html/dom/idlharness.any.js` **1,501/1,386/1 → 1,691/1,196/1** (+190);
  - URL 77/0/0, uievents 146/0/0, geometry 158/0/39, selection-api 65/14/0.
- XSLT (`978129dbe`, `1894fccd9`): real DOM `XSLTProcessor` over `ae-xslt`
  (brand/required-arg checks, stylesheet import, parameters, reset,
  document/fragment transforms). Fresh 14-file selection
  **1,955/161/39 → 1,969/147/39** (+14; 0 PASS→FAIL regressions);
  `dom.idlharness` **1,243/18/0 → 1,257/4/0**. 7 new integration tests.
- **HTML wave 3 (`m04c/html`, cherry-picked `dc62daa06..4f8e497ae` +
  evidence `78b6ebfe7`)**: 18 implementation commits add real tables (implicit
  `tbody`, live row/cell collections, section/caption APIs), dialog state and
  methods, `Origin`/`Origin.from`, HTML event interfaces and `MessageEvent`/
  `StorageEvent` members, Canvas 2D/TextMetrics/OffscreenCanvas/ImageBitmap/PNG,
  form labels/selection/choice/meter/progress APIs and named constructors,
  media/tracks/cues, option/all/radio collections and `DOMStringList`, Web
  Storage surfaces, Navigator/plugins/UserActivation/External, replaceable
  `external`, Document metadata/collections/markup/insertion/streaming HTML,
  Element/ShadowRoot/HTMLElement members, Window globals/BarProp/operations/
  receiver checks, `DataTransfer`/`DragEvent`, and marquee state. Fresh WPT:
  - `html/dom/idlharness.any.js` **1,691/1,196/1 → 2,519/368/1**
    (+828 pass, **0 PASS→FAIL regressions, 0 errors**; missing interfaces
    unchanged at 4: `PerformanceEntry`, `PerformanceObserverEntryList`,
    `Touch`, `TouchList`);
  - 14-file selection **1,969/147/39 → 1,977/139/39** (+8, all in
    `FileAPI.idlharness.any.js`; 0 regressions).
  - Focused lane: `ae-js-vm`+`ae-runtime`+`ae-dom` Clippy/fmt clean,
    `ae-dom` 184 lib, `ae-runtime` 137 lib + 59 new integration tests,
    `html/dom` receipts in `evidence/moonshot04/idl-4-2026-12-21.md`.
- Focused: `ae-js-vm` 504 lib (after spec-current reflection/TimerHandler test
  updates `501eff60f`), `ae-runtime` 137 lib, `ae-dom` 184 lib, `dom_bridge`
  61/61, xpath 6, validation 2, html_surface 1, html_reflection 2, xslt 7,
  `interactive_input` 23/23.
- Still open: remaining HTML/DOM idlharness failures (**368**, concentrated in
  EventSource, Navigation/Workers/BroadcastChannel/VisibilityState, Sanitizer,
  ElementInternals/CustomStateSet/CloseWatcher, plus partial Window/Canvas/
  media/forms edges; see `evidence/moonshot04/idl-4-2026-12-21.md`), XPath
  variables/namespace axes, XSLT external document loading and output-method
  edge behavior.

### Networking

- Wave-1 (`fb0b8a48f`...`914adc7fc`): RFC 9111/5861 cache freshness/validators/
  stale extensions, CSP/CORS/HSTS/secure contexts, RFC 6265bis cookies/CHIPS,
  HTTP/2 framing/HTTP/3 SETTINGS.
- Wave-2 (`02bf7085a`, `cbec2dc3e`, `0f7594d35`, `60b47abdd`, `620a73ba0`,
  `843e01544`): RFC 9110/9111 byte-range parsing and partial-content cache
  combining/serving, async stale-while-revalidate background refresh, HSTS
  IDNA/trailing-dot/IP-literal canonicalization, SameSite Default/Lax-allow-
  unsafe and configurable third-party policy.
- `ae-net` lib tests **179 → 206 → 230**, MIME 4/4; fresh WPT URL
  **4,338/4,338**, URLSearchParams **78/78**, Encoding **3,889/3,889**, Fetch
  **64/64**.

### Accessibility

- Style/shadow-aware SnapshotProjection and AccName rules; static WPT a11y
  runnable assertions **1,088/1,088 → 1,188/1,188** (+100); 7 skipped, 18
  unsupported documented in `evidence/moonshot04/a11y-2026-12-20.md`.

### Host process boundary and child authority

- Protocol v4 accessibility IPC + renderer-death settlement (`28a334836`,
  `7ea179919`, `afaec8a12`, `d5d65d320`); direct shadow call sites 40 → 32.
- Protocol v5 child-authoritative state/input/selection/geometry/history/
  animation/raster/animation tick (`4513e2a99`, `f164595fc`, `96c6d6a37`):
  direct `.embed()` call sites in `interactive/mod.rs` **32 → 1** (only the
  documented `with_root_document` compatibility seam); 8 shadow-mirror
  `.embed_mut()` sites remain and are listed in
  `evidence/moonshot04/host-2-2026-12-21.md`.
- Protocol v6 adds the `ActivationTarget::Clicked` tag to `DomOp::Activate`:
  a v5 peer refuses the handshake instead of failing on the first trusted
  click. A stale v5 renderer can no longer negotiate with a v6 kernel.
- Fixed host-lane Clippy (`a0df62732`, `89296fd1d`) and removed the broker's
  unconditional `setTimeout(sweep, 0)` which left a fake pending timer on every
  brokered document (`13043eb0f`); child-authoritative wake/tick tests pass.

### Integrator / CI / cross-platform

- `71f3d1762`: corpus provisioning now applies declared local patches from
  `tools/ci/corpus-patches/` to clean checkouts; verify-only stays read-only;
  payload digests checked; 24 `tools/ci` tests pass.
- `8b3e7b0a5`: strict-provenance `MAP_FAILED` construction via
  `std::ptr::without_provenance_mut`; GitHub `Miri Strict Provenance` passes.
- `f0f675bd7`: h2 loopback test drains/half-closes to avoid RST-before-read,
  and progressive-shell tests are serialized in their binary to remove
  scheduler contention; engine thresholds unchanged; GitHub native Linux
  x86-64 and Linux arm64 `Verify` jobs pass on that commit.
- `501eff60f`: updated reflection/TimerHandler unit tests to current specs after
  HTML wave added `outerHTML` setter and DOMString `TimerHandler`.
- `7b0dda764`: moved `MessageChannel` native IDs into the free 5100..5110 gap
  with compile-time bounds assertions after HTML lane's `port1`/`port2` IDs
  collided with `Document.cookie` (4088/4089); restored `document.cookie` and
  `dom_bridge` 61/61.
- `1b9b64926`: guarded renderer pointer-down and host edit mirroring with
  `typeof selectionStart === 'number'` so selection-capable-only
  `setSelectionRange` never throws on checkboxes/radios/buttons; restored
  live-document checkbox clicking (`interactive_input` 23/23).
- `0d6462e1f` / `d8f6e8a1b`: progressive-shell delayed image/font fixture now
  uses an explicit latch instead of racing a fixed 380 ms server delay; engine
  thresholds unchanged; Linux `progressive_shell` 9/9 repeated.
- Linux arm64 cross/emulation evidence: check and Clippy for
  `aarch64-unknown-linux-gnu` exit 0; QEMU `ae-ipc` 7/7 and `ae-ipc-schema`
  8/8.
- All `src` unsafe budgets unchanged; ledger 0 violations.

### Follow-up lanes integrated

All declared Moonshot 04 follow-up lanes (networking, API/IDL, CSS shapes,
XSLT, host child-authority, and HTML wave 3) are integrated on `main`. No
implementation lane remains active; the remaining work queue below is
unmeasured or unimplemented scope.

## Remaining work queue (honest)

- Native Linux arm64 and Wayland gate; macOS full verify is green on GitHub
  native arm64 CI; local macOS host remains blocked by launchd/XPC.
- Full WPT with wptserve/testdriver across all standard directories, with
  Chrome/Firefox/Safari differential oracles; full Test262 all four tiers;
  10,000-site corpus and 300 app journeys; pinned perf lab
  (Speedometer/JetStream/MotionMark) plus memory/energy comparisons against
  Chrome.
- Web API/IDL gaps listed above; remaining shadow `.embed_mut()` mirrors and
  legacy window painter; selection/clipboard/edit/form activation paths tied to
  the `with_root_document` seam.
- Networking: incomplete-200/proactive range request completion, partials in
  revalidation/SWR, HSTS preload list, full COOP/COEP/CSP integration.
- Accessibility real screen-reader task suites; 7 skipped / 18 unsupported
  corpus rows.
