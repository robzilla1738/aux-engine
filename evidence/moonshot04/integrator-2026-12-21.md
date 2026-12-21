# Moonshot 04 follow-up wave — integrator log (2026-12-21)

Starting point: `5732505e423503dc46c4a145705ee12a276bb239` (Moonshot 04 wave 1).
Work is integrated on local `main` and pushed to
`github.com/robzilla1738/aux-engine` as verified. All workers commit on
`m04b/*`/`m04c/*` branches in isolated worktrees; the integrator cherry-picks
and verifies on `main`.

## Integrated on main before this follow-up wave

- `71f3d1762228e20f02691059f931996665c1709a` — **ci: apply declared corpus
  patches during provisioning**. The repository's five declared local WPT
  patches (in `corpus-local-patches.toml`) are now stored under
  `tools/ci/corpus-patches/` and applied by `provision-corpora.ts` to clean or
  re-pinned checkouts. This makes CI reproduce the same patched corpus as local
  runs; `--verify-only` stays read-only, undeclared/drifted changes still fail,
  payload digests are verified, and two new `tools/ci/test_provision.py` tests
  cover application and missing payload failure. `python3 -B -m unittest
  discover -s tools/ci -p 'test_*.py'`: 24 tests OK; `pnpm lint` 0/0; local
  provisioning reports the five declared local patches accepted.

## Networking lane m04b/net (integrated)

`evidence/moonshot04/net-2-2026-12-21.md`; commits
`02bf7085a`, `cbec2dc3e`, `0f7594d35`, `60b47abdd`, `620a73ba0`, `843e01544`
(cherry-picked from branch `6e1f172a0..67875d238`):

- RFC 9110/9111 byte-range parsing, 206 storage/combining, cached range serving
  and 416 handling; async stale-while-revalidate background refresh; HSTS
  IDNA/trailing-dot/IP-literal canonicalization; SameSite Default/Lax-allowing-
  unsafe and configurable third-party cookie policy.
- `ae-net` lib tests **206 → 230** (+24), MIME 4/4; fresh WPT receipts URL
  4,338/4,338, URLSearchParams 78/78, Encoding 3,889/3,889, Fetch 64/64;
  Clippy `-D warnings` and fmt clean per lane evidence.

## Linux arm64 portability evidence (not a native gate)

On Boat VM `bx_uuv9a5qv` (x86-64 host) with `aarch64-unknown-linux-gnu` target,
`gcc-aarch64-linux-gnu`, and `qemu-aarch64`:

- `cargo check --workspace --all-targets --target aarch64-unknown-linux-gnu
  --offline`: **EXIT 0** (finished 1m58s).
- `cargo clippy --workspace --all-targets --target aarch64-unknown-linux-gnu
  --offline -- -D warnings`: **EXIT 0** (finished 1m27s).
- Under `qemu-aarch64 -L /usr/aarch64-linux-gnu`:
  `cargo test -p ae-ipc -p ae-ipc-schema --target aarch64-unknown-linux-gnu
  --offline` — **ae-ipc 7/7, ae-ipc-schema 8/8** pass, including the
  SCM_RIGHTS descriptor round-trip and shm damage-row tests.
- This is cross-compilation and emulated execution evidence only; native
  Linux arm64 `cargo xtask verify` remains unmeasured (no arm64 host).

## Test262 all-tier note

A full `test262_runner --tier all --jobs 8` release run was started on the VM
against the pinned 275 MB Test262 corpus. It emitted progress through 14,000
cases, then spent 10+ minutes at ~700% CPU / ~8 GB RSS without logging the next
2,000-case milestone. Follow-up isolation showed that the `built-ins/RegExp`
directory alone exceeds a 20 s timeout with either 4 or 1 workers on this VM;
individual heavy tests such as
`character-class-escape-non-whitespace.js` take ~4.3 s each on every tier
(tier 0 4.39 s, tier 1 4.26 s, tier 2 4.02 s, tier 3 2.03 s) and exit
successfully. The full run was therefore terminated as too slow to complete
here, not claimed as passed or hung; a per-tier full receipt remains open.
Existing tier-0 (52,336/52,336) and tier-2 (42,481/52,218, stale flag)
receipts remain the only full-tier measurements.

## API/IDL lane m04b/api (integrated)

`evidence/moonshot04/idl-2-2026-12-21.md`; commits `d269c75b0`,
`8815e7594`, `644e57857`, `e6d81baf1`, `1d6184679`:

- Real XPath 1.0 evaluation and DOM XPath interfaces (`XPathEvaluator`,
  `XPathExpression`, `XPathResult`, `Document.createExpression/NSResolver/evaluate`
  plus runtime tests); live HTML constraint validation/`ValidityState`;
  HTML event handler attributes and interface method enumerability; HTML
  token-list and reflected attribute surfaces.
- Fresh idlharness (0 PASS→FAIL regressions): 14-file selection **1,895/221/39
  → 1,955/161/39** (+60 pass); `html/dom/idlharness.any.js` **1,501/1,386/1 →
  1,691/1,196/1** (+190 pass); URL 77/0, uievents 146/0, geometry 158/0/39,
  selection-api 65/14 unchanged.
- Focused tests: `ae-js-vm` 503 lib, `ae-runtime` 137 lib, `ae-dom` 180 lib,
  new xpath 6, validation 2, html_surface 1, html_reflection 2, `dom_bridge`
  61; Clippy clean per lane evidence.

## CSS shapes completion lane m04b/css (integrated)

`evidence/moonshot04/css-shapes-2-2026-12-21.md`; commits `df2f5381d`,
`d0a6b9f45`, `9e82bb7c8`, `a3778d15b`, `28ece0b15`, `13dcf9ac2`,
`f57148a04`, `95b59b98c`, `4d919b838`:

- WPT `css/css-shapes`: **164/245 → 245/245 pass, 0 fail, 0 error, 0 skip**
  (baseline was 30/245; +215 net over the wave). Shape images (`url()` bitmaps
  and linear/repeating-linear gradients) with `shape-image-threshold`,
  vertical/sideways shape axes and glyph paint, shaped-float line wrapping and
  RTL fragmented inline edges, positioned float paint layers, preload link load
  events, ICC D50→D65 adaptation, and viewport-clipped reftest screenshots.
- Fresh ratchets on the lane tree: `css-color` 320/321, `css-display` 226/226,
  `css-nesting` 17/17, `css-shadow` 114/114; aggregate **677/678 recursive
  pairs, 676 pixel-identical, 0 fail, 1 skip**; no thresholds/metadata/
  exclusions/budgets changed.
- Tests: `ae-css/ae-style/ae-layout/ae-codec` 1,303 passed, 0 failed, 1
  ignored; `ae-paint` 149 passed excluding host-blocked GPU test; headless lib
  62; reftest runner 27; new shape-image/threshold/vertical/preload/ICC/
  screenshot guards. `golden_pages` on integrated main still passes 6/0/1
  ignored.

## XSLTProcessor lane m04c/xslt (integrated)

`evidence/moonshot04/idl-3-2026-12-21.md`; commits `978129dbe`, `1894fccd9`:

- Implemented real DOM `XSLTProcessor` over `ae-xslt` (Web IDL branding,
  required args, stylesheet import/validation, parameters, reset,
  `transformToDocument`/`transformToFragment` via runtime XML parse/import,
  error returns), with 7 integration tests in `ae-runtime/tests/xslt.rs`.
  Added `ae-xslt` dependency edge to `crates/ae-js-vm/Cargo.toml` and
  `Cargo.lock` (root Cargo.toml unchanged).
- Fresh 14-file idlharness: **1,955/161/39 → 1,969/147/39** (+14 pass, 0
  PASS→FAIL regressions); `dom.idlharness.any.js` 1,243/18/0 → **1,257/4/0**.
  Focused tests: `ae-js-vm` 503 lib, `ae-runtime` 137 lib, xslt 7, combined
  xpath/validation/html_surface 16; Clippy clean.

## Progressive-shell fixture synchronization

`0d6462e1f` replaces the fixed 380 ms image/font delay in
`crates/ae-shell/tests/progressive_shell.rs` with an explicit latch released
after the white-first-paint assertion. The engine still must pass
CriticalReady <350 ms, commit <600 ms, pending>=2, white early pixel,
interactive input, Phase 2 events, and blue final pixel; no engine threshold
changed. Reproduced 9/9 three times on Linux x86-64.

## Host child-authority lane m04b/host (integrated)

`evidence/moonshot04/host-2-2026-12-21.md`; commits `51e43d3ba`,
`66764a503`, `80ad9e890` (branch `4513e2a99..96c6d6a37`):

- Protocol v5 routes child-authored state, focus, selection/clipboard/edit
  operations, activation/forms, focus map, geometry, history snapshots,
  animation/tick reads, raster reads and preload script scanning over IPC.
- Direct `.embed()` call sites in `crates/ae-shell/src/interactive/mod.rs`:
  **32 -> 1** (remaining is the documented `with_root_document` compatibility
  seam); 8 `.embed_mut()` shadow-mirror/wiring sites remain and are listed
  honestly in the lane receipt.
- New `crates/ae-shell/tests/host_child_authority.rs` 5 tests plus existing
  `a11y_child_authority` 1, `interactive_input` 23, `mac_input_journeys` 6,
  `renderer_loss_pending` 1; `ae-ipc-schema` 8, `ae-ipc` 7, `ae-kernel` 17,
  `ae-renderer` 3 pass per lane run.

## Integrator follow-up fixes after host integration

- `a0df62732`: Clippy annotations for v5 wire DTO `DocumentState` and
  `encode_dom_result`/`decode_dom_result` codecs.
- `89296fd1d`: Clippy cleanup in `ae-renderer/page.rs` and
  `ae-shell/interactive/geometry.rs` (duplicate dead_code attr, scoped JS index
  cast, clone_from, no redundant owned-string clone).
- `13043eb0f`: removed the broker shim's unconditional `setTimeout(sweep, 0)`.
  That timer remained queued on every brokered child document, making
  child-authoritative `next_wake_deadline_ms` return `Some(0)` and making an
  idle first tick report `callbacks_ran=true`. DOMContentLoaded/load sweeps
  remain and the appendChild/createElement src hooks stay. This fixed all four
  `cpu_waste_regression` failures exposed by child-authoritative state.

## HTML surface conformance lane m04c/html (integrated)

`evidence/moonshot04/idl-4-2026-12-21.md`; 18 implementation commits from
`m04c/html` (lane base `1894fccd9`, lane implementation HEAD `fadee86b0`)
cherry-picked onto `main` as `dc62daa06..4f8e497ae`, with evidence/report
commit `78b6ebfe7` and spec-current test update `501eff60f`:

- Tables (implicit `tbody`, live `rows`/`cells`/`tBodies` collections, section/
  caption/row/cell APIs), dialog state/methods, `Origin`/`Origin.from`, HTML
  event interfaces and `MessageEvent`/`StorageEvent` members, Canvas 2D +
  TextMetrics/OffscreenCanvas/ImageBitmap/PNG, HTML form labels/selection/
  choice/meter/progress/named constructors, media tracks/cues, option/all/
  radio collections and `DOMStringList`, Web Storage surfaces, Navigator/
  plugins/UserActivation/External, replaceable `external`, Document metadata/
  collections/markup/streaming insertion, Element/ShadowRoot/HTMLElement
  APIs, Window globals/BarProp/operations/receiver checks, `DataTransfer`/
  `DragEvent`, and marquee state.
- Fresh WPT `html/dom/idlharness.any.js`: **1,691/1,196/1 →
  2,519/368/1** (+828 pass, **0 PASS→FAIL regressions, 0 errors**; missing
  interfaces unchanged: `PerformanceEntry`, `PerformanceObserverEntryList`,
  `Touch`, `TouchList`). Fresh 14-file selection: **1,969/147/39 →
  1,977/139/39** (+8, all `FileAPI.idlharness.any.js`; 0 regressions).
- Lane focused tests: `ae-dom` 184 lib, `ae-runtime` 137 lib + 59 new
  integration tests across 15 binaries, `ae-js-vm`/`ae-runtime`/`ae-dom`
  Clippy and fmt clean. Honest remaining gaps are listed in the lane receipt
  (368 HTML/DOM failures, 4 missing interfaces, buffered streaming parser,
  conservative sanitizer, solid-color Canvas gradients/patterns, in-memory
  media state, no Navigation/Workers/EventSource/BroadcastChannel, etc.).

## Integrator fixes after HTML lane integration

- `501eff60f`: updated `ae-js-vm` unit tests to current specs after HTML wave
  exposed an `outerHTML` setter and DOMString `TimerHandler`; `ae-js-vm` lib
  504/504.
- `7b0dda764`: `MessageChannel.prototype.port1`/`port2` expanded messaging
  native IDs to 4080..4089 and collided with `N_DOM_COOKIE`/`N_DOM_COOKIE_SET`
  (4088/4089), routing `document.cookie` to the MessageChannel brand check and
  throwing `Illegal invocation`. Moved the messaging block to the free
  5100..5110 gap between XSLT and HTML table natives and added compile-time
  bounds assertions. `dom_bridge` 61/61 including the cookie/font test.
- `1b9b64926`: HTML lane made `setSelectionRange` throw `InvalidStateError` on
  selection-unsupported input types per HTML; renderer pointer-down and shell
  host edit mirroring previously called it on any element with string `value`.
  Both now require `typeof selectionStart === 'number'`. Live checkbox click
  passes and `interactive_input` is 23/23.

## Latest integrated Linux x86-64 verification

On current `main` through `1b9b64926` (all of net, API, CSS, XSLT, host, HTML
and integrator fixes), `cargo xtask verify` on Boat VM `bx_uuv9a5qv`: **EXIT
0**; all gates green; workspace tests **5,035 passed, 0 failed, 13 ignored**
across 209 test binaries and 53 doc-test groups (262 result groups). Log
stored as `evidence/moonshot04/verify-linux-x86_64-2026-12-21.log` (420,176
bytes, 6,783 lines, sha256
`c816aafa6f0789de8428820df91febd869e8c344724a19ddea14929d0494c889`).

## GitHub Actions CI (native three-platform + Miri)

Pushed to `origin/main` (robzilla1738/aux-engine) and monitored via API:

- `Miri Strict Provenance`: initially failed on baseline
  `const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void` in
  `crates/ae-ipc/src/shm.rs` under `-D implicit-provenance-casts`. Fixed with
  `std::ptr::without_provenance_mut::<c_void>(usize::MAX)` (`8b3e7b0a5`);
  Miri job `156929344869` (run `50845656805`) and `156981168076` (run
  `50860558887`) both **SUCCESS**.
- `Verify (Linux x86-64)` healthy jobs `156929345255` and `156981168478`,
  `Verify (Linux arm64)` jobs `156929345385` and `156981168744`, and
  `Verify (macOS arm64)` job `156981168689` are all **SUCCESS** on native
  GitHub runners (run `50860558887` at `1b9b64926` includes HTML integration
  and fixes; both oracle jobs `156981168662` and `156981168374` also passed).
- Before the stabilization fixes, Linux x86-64 failed only
  `progressive_shell` commit <600ms under nine-test parallel contention, and
  Linux arm64 failed only `h2::tests::live_loopback_h2_get_round_trip` with
  RST-before-read. `f0f675bd7` serializes progressive_shell tests within their
  binary (thresholds unchanged) and makes the h2 loopback server half-close
  and drain while the client drops before joining.
- Local macOS remains blocked on host launchd/MTLCompilerService as above;
  native macOS arm64 is now measured green by GitHub CI.

## Lane status

All declared follow-up lanes for Moonshot 04 (networking, API/IDL, CSS shapes,
XSLT, host child-authority, and HTML wave 3) are integrated and verified on
current `main`. No implementation lane remains active; the open items are the
unmeasured gates and honest gaps listed in the status dashboard and lane
receipts. GitHub Actions CI run `50860558887` at `1b9b64926` completed
all-success: Miri, both oracle jobs, and native Linux x86-64, Linux arm64, and
macOS arm64 Verify jobs.
