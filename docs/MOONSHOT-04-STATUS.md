# Moonshot 04 — running status and dashboard

Baseline `main` SHA: `c9ea729c5095e3a9e58a805a8b34b57212eaaa94`
(2026-12-20). Governing plan: [MOONSHOT-04-AGENT-HANDOFF.md](MOONSHOT-04-AGENT-HANDOFF.md).
Baseline evidence: [BASELINE.md](../evidence/moonshot04/BASELINE.md).
Integrated wave: local `main`, not pushed (2026-12-21).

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

## Gate state at integrated wave

| Gate | Result | Note |
| --- | --- | --- |
| macOS arm64 `cargo xtask verify` | **FAILED (exit 101) at workspace tests — host GPU compiler unavailable** | Build (13m48s) and workspace Clippy `-D warnings` passed on this host. `ae-compositor` test `present::tests::metal_offscreen_frame_matches_the_gpu_hal_triangle` failed: `Unable to reach MTLCompilerService … Connection init failed at lookup with error 141 - Reentrancy avoided`; `launchctl print gui/501` / `user/501` fail with 141 and `dscl` fails (`eServerError`), so this host cannot reach the user launchd/XPC domain. Workspace tests stopped at that pre-existing GPU-environment failure; later verify stages were not reached in that local run. |
| Linux x86-64 `cargo xtask verify` | **EXIT 0 — all gates passed** | Boat large VM `bx_uuv9a5qv` (Ubuntu 24.04 x86-64, 8 vCPU, 15 GiB, rustc 1.99.0); 4,902 passed / 0 failed / 13 ignored; log sha256 `da3f270ec499b50b0639d639b323eb2aec1438953dc04568b076dd814cebbcbc`. |
| Linux arm64 `cargo xtask verify` | **unmeasured** | No arm64 hardware/VM available; CI workflow exists but not executed here. |
| Full WPT (all standard directories, wptserve + testdriver) | **unmeasured** | Targeted WPT CSS shapes, CSS reftest ratchets, IDL harness slices and a11y corpus run below. |
| Full Test262 all four tiers | **not rerun in this wave** | Baseline Tier 0 remains 52,336/52,336; tier-2 stale receipt remains flagged; tier-1/tier-3 unmeasured. |
| 10,000-site corpus / 300 app journeys | **unmeasured** | No new site corpus run in this wave. |
| Pinned perf lab (Speedometer/JetStream/MotionMark vs Chrome) | **unmeasured** | No new perf-lab run in this wave. |
| Unsafe ledger | **0 violations, budgets unchanged** | `ae-audio` Tier 0 attribute restored; no new `unsafe` or ledger budget increase. |

## Integrated wave results (local `main`, one wave commit)

Baseline lane commits are cherry-picked with `-n` into one integrated wave
commit so the full Linux/macOS gates verify the combined tree once. Every lane
retains its own commits on `m04/*` branches.

### Ground truth and Web APIs

- **IDL lane** (`da7a11b24`, `c58eef7a8`): Web IDL descriptor/enumerability,
  required-argument validation, interface/mixin hierarchy, native reflected
  attributes, shadow/slot reflection, event/URL surface fixes and regression
  tests. Fresh idlharness receipts in `evidence/moonshot04/`:
  - 14-file selection: **1,895 pass / 221 fail / 39 unsupported** of 2,155
    (baseline stale receipt 1,496 / 620 / 39) — +399 pass.
  - `html/dom/idlharness.any.js`: **1,501 pass / 1,386 fail / 1 unsupported**
    of 2,888 (stale 1,102 / 1,785 / 1) — +399 pass (fresh local pre-fix 1,173).
  - `url`: 77/0 fail/0 unsupported; `uievents`: 146/0/0; `geometry`: 158/0/39;
    `selection-api`: 65/14/0.
  - Focused tests: `ae-js-vm` 500 lib, `ae-runtime` 137 lib, `ae-dom` 180 lib;
    integrator selection/message fixes bring `dom_bridge` to **61/61**.
- **Accessibility lane** (`fcf67bd0f`, `fdbdb49ee`, `568780592`):
  style/shadow-aware SnapshotProjection and AccName rules; WPT static a11y
  corpus runnable assertions **1,088/1,088 → 1,188/1,188** (+100), with 7
  skipped and 18 unsupported (all documented in
  `evidence/moonshot04/a11y-2026-12-20.md`).
- **Host lane** (`28a334836`, `7ea179919`, `afaec8a12`, `d5d65d320`):
  protocol v4 `Accessibility` / `AccessibilityDone` IPC, child-authoritative
  accessibility/focus queries and real-renderer proof, renderer-death pending
  request settlement (`KernelError::Exited`) with kill -9 test, shadow call
  sites in `interactive/mod.rs` **40 → 32**. New integration tests
  `a11y_child_authority` and `renderer_loss_pending` pass.
- **Networking lane** (`fb0b8a48f`, `45d53f26d`, `e25b9f747`, `37c4ca72a`,
  `867c53dc6`, `914adc7fc`): RFC 9111/5861 HTTP cache freshness, validators
  and stale extensions; CSP/CORS/HSTS/secure-context fixes; RFC 6265bis
  cookie parsing/path/CHIPS; HTTP/2-framing, HTTP/3 SETTINGS and QPACK checks.
  Focused `ae-net` lib **179 → 206** tests; fresh corpus receipts:
  URL **4,338/4,338**, URLSearchParams **78/78**, Encoding **3,889/3,889**,
  Fetch **64/64**.
- **CSS shapes lane** (`edacdaa19`, `da2d713f3`):
  `shape-outside` / `shape-margin` float exclusion geometry with real
  `path()`/`shape()` parsing and polygon flattening, `half-border-box`, atomic
  inline `clear` line clearance and per-glyph horizontal pixel snapping. WPT
  `css-shapes`: baseline **30/245**, initial commit **145/245**, final
  **164/245** (+134 net, zero regressions among all 30 baseline-passing
  pairs; 78 fail + 3 upstream `reftest-wait` errors honestly recorded). Fresh
  integrated ratchets: `css-color` **320/321** (1 upstream skip),
  `css-display` **226/226**, `css-nesting` **17/17**, `css-shadow`
  **114/114**; aggregate **677/678 recursive pairs pass, 676
  pixel-identical, 0 fail, 1 skip**. Intentional glyph-snap goldens
  regenerated and verified (`golden_pages` 6 pass / 1 ignored).

### Integrator fixes (root-cause, baseline regressions closed)

1. `ae-runtime/dom/hit_test.rs`: grouped hit-walk arguments into `HitWalk`
   (fixes baseline Clippy `too_many_arguments` failure).
2. `ae-appkit/platform.rs`: non-macOS `SurfaceKey` test alias and cfg-gated
   import; Linux all-targets check clean.
3. `ae-runtime/dom.rs`: Selection operations use the live range source of
   truth while mirroring the primary document snapshot; saved `Range` survives
   `removeAllRanges` (Selection API §5). Fixes 7 pre-existing `dom_bridge`
   failures; **61/61** pass.
4. `ae-js-vm/exec/{messaging,web_platform}.rs`: write `MessageEvent.data`
   through `dom_event_set_detail` instead of assigning through the Web IDL
   getter-only prototype accessor.
5. `ae-ipc/shm.rs`: Linux/Darwin-exact `msghdr`/`cmsghdr` layout, `O_*`/
   `SOL_SOCKET` constants and cmsg validation; new SCM_RIGHTS round-trip test
   `passes_a_descriptor_with_a_frame`; `ae-ipc` **6/6** on Linux x86-64.
6. `ae-gc/trusted_space.rs`: persistent SATB concurrent cell directory across
   cycles; `satb_latency` p99 515.67 µs → 31.8 µs, 5/5 runs pass without
   changing the 500 µs threshold.
7. `ae-jit/tests/tmp_probe*.rs`: removed two no-assertion tracked probes that
   hardcoded `.corpora/test262` and failed fresh Linux checkouts.
8. `ae-renderer/page.rs`: removed renderer child `NetLoader` path for HTTP(S)
   documents (layout queries must not block on network I/O); added
   `http_document_layout_never_opens_network_connections` guard. Linux
   `progressive_shell` 9/9 passes in ~1 s.
9. `ae-audio/lib.rs`: restored Tier 0 `#![forbid(unsafe_code)]` lost in the
   resumed wave; `cargo xtask ledger` 0 violations with all budgets unchanged.
10. `ae-testing/src/wpt_dom_prelude.js` + `oxlint.config.ts`: fixed 11 latent
    Oxlint errors (shadowed parameter/loop names, unused catch bindings, and
    added `__wptFrame`/`__wptNavigated` to the cross-engine protocol allow
    list); `pnpm lint` 0 warnings / 0 errors.
11. `ae-shell-headless/tests/golden/{block,inline,flex-grid}.png`: regenerated
    for the intentional per-glyph horizontal pixel snapping after verifying
    only glyph ink regions changed; deterministic and CLI parity tests pass.

## Baseline capability ledger

| Track | Latest recorded baseline result | Open |
| --- | --- | --- |
| G Ground truth | Four CSS reftest ratchets hold 677/678 recursive pairs (one upstream `rel=mismatch` skip); WPT DOM `nodes` 11,333/14,033, `ranges` 27,484 pass, `collections` 55/55; `html/dom/idlharness` 1,102/2,888; `dom.idlharness` 1,496/2,155; URL 4,338/4,338; Encoding 3,889/3,889; MIME 100%; Wasm core 65,492/65,492 + threads 459/459. | Full WPT harness with wptserve/testdriver and Chrome/Firefox/Safari oracles; ranked whole-corpus queue; CI-generated dashboard. |
| K Process/security | Sandboxed `ae-renderer` child owns page DOM/JS/style/layout/paint; non-blocking IPC; child frame ring; resource broker; host tests green. | Shadow call sites 32 → 0; Linux sandbox parity; IPC fuzzing; OOPIFs; process taxonomy beyond renderer. |
| N Networking | URL/Encoding/MIME corpora exact; HTTP/1.1/2/3 and policy modules with unit tests. | Streaming everywhere; byte-range cache; async stale-while-revalidate; full cache/cookies/CORS/CSP/COOP/COEP conformance; beat Chrome LCP. |
| J JS/Wasm | Tier 0 Test262 52,336/52,336; nine-directory native union 1,311/1,328 (17 never-native parse negatives); Wasm current-spec core exact. | All four tiers on full Test262; module/async compiled paths; 99.8% gate; Speedometer/JetStream parity. |
| R Rendering | CSS reftests 677/678; css-backgrounds 359 pass; static style/layout/paint pipeline. | shape images/gradients, vertical writing-mode fidelity, margin-trim, text-box-trim, initial-letter, css-grid/break/text/flexbox; GPU compositor parity. |
| W Web APIs | DOM/idlharness slices running; extensions, SDK, agent surfaces. | Every interface from webref IDL; 100% Interop/Baseline; forms/editing/IME/device/WebAuthn; XPath/XSLT. |
| S Storage/workers | Durable WAL store, quota/LRU, Cache/OPFS/IndexedDB additions, worker clone/lifecycle. | JS/runtime wiring, WPT IndexedDB/service-workers/streams adapters, offline app survival. |
| M Media | 100 leaf tests across audio/codec/PDF/WebGPU/WebNN/WebRTC; PNG/JPEG/WebP/BMP/ICO; PDF display list/raster. | WPT media adapters, hardware decode/overlay, MSE/EME/WebCodecs/WebRTC, L3 media sites. |
| A Accessibility | Static WPT accessibility assertions 1,188/1,188 runnable; AccName/AAM rules. | 7 skipped + 18 unsupported corpus rows; real screen-reader task suites. |
| P Platforms | macOS arm64 active; Linux code paths compile per prior receipts. | Linux x86-64/arm64 full verify + native runs; Windows/Android/iOS. |
| X Assurance | Zero unsafe violations; Miri/strict provenance CI workflow; fuzz targets exist; model proofs separate. | Continuous fuzzing incl. new IPC; ledger decreases; external red team. |
| Y Agent-native | Structured snapshots, provenance, actions, replay. | Meet SPEC agent latency/determinism targets across isolated frames. |

## Active swarm lanes (Moonshot 04 wave 1)

| Lane | Track | Branch / worktree | Objective | Result |
| --- | --- | --- | --- | --- |
| `idl` | W/G | `m04/idl` · `worktrees/m04-idl` | WPT WebIDL/DOM conformance root causes (enumerability, argument/length/brand validation, existing member gaps) with fresh idlharness receipts. | **integrated** |
| `css` | R | `m04/css` · `worktrees/m04-css` | `shape-outside` + `shape-margin` float exclusion geometry; preserve four reftest ratchets; measure `css-shapes`. | **integrated** |
| `net` | N | `m04/net` · `worktrees/m04-net` | SPEC §6/§7 networking/security-policy/parser conformance fixes and tests. | **integrated** |
| `host` | K | `m04/host` · `worktrees/m04-host` | Reduce `ae-shell` shadow document call sites via child-authoritative IPC with generation checks and tests. | **integrated** |
| `a11y` | A | `m04/a11y` · `worktrees/m04-a11y` | Style/shadow-aware accessibility projection and AccName rules; convert skipped WPT assertions to runnable passes. | **integrated** |

## Integration log

| SHA | Lane | Purpose | Verification |
| --- | --- | --- | --- |
| `c9ea729c5` | baseline | Local main baseline | full verify failed at Clippy (`too_many_arguments`) |
| integrated wave (HEAD) | integrator | Moonshot 04 wave: IDL, CSS shapes, networking, host child-authority, a11y, integrator root-cause fixes | Linux x86-64 verify exit 0 (4,902 passed / 0 failed / 13 ignored); macOS arm64 build + Clippy pass, workspace tests blocked at host `MTLCompilerService` XPC error 141 |

## Remaining work queue (honest)

- Linux arm64 native `cargo xtask verify` and Wayland gate.
- Full WPT with wptserve/testdriver (all directories) and Chrome/Firefox/Safari
  differential oracles; full Test262 all four tiers; 10,000-site corpus and 300
  app journeys; pinned perf lab (Speedometer/JetStream/MotionMark) and memory/
  energy comparison against Chrome.
- CSS remaining `css-shapes` failures documented in
  `evidence/moonshot04/css-2026-12-20.md` (notably shape images/gradients and
  vertical writing-mode paint differences).
- Host shadow call sites 32 → 0; IPC fuzzing; Linux sandbox parity; remaining
  DOM/idlharness API gaps (XPath/XSLT, form validation, HTML interface surface).
