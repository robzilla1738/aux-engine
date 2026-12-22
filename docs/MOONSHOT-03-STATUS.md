# Moonshot 03 — running status

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

> **Finished record.** This covers work through December 20, 2026. "Current" below
> means at the time of writing. For current results, read [STATUS.md](STATUS.md).

Updated by the integrator as milestones land. Governing plan:
[Aux-Moonshot-03-Agent-Handoff](MOONSHOT-03-AGENT-HANDOFF.md) (source of the
node letters B, C, H, U, P, I, N, J, D, S, W, A, Q).

Nothing here is an acceptance decision for a roadmap node.

**Last fully verified push: `37cdbae58`** (2026-12-18). A resumed wave on
2026-12-19/20 (see the next section) is committed after it; `cargo xtask verify`
has not yet been re-run on the resumed commit, so treat it as per-lane verified
plus the targeted gates listed below, not as a full-gate green tree. Earlier
integrated slices: `57ff5bd28` / `2b35a9270` / `b3fefcb31`.

## Resumed wave, 2026-12-19/20 (after `37cdbae58`)

Work resumed with a parallel fleet on the parked list and the roadmap's open
acceptance lines.

| Lane | Result |
| --- | --- |
| **Wasm (N16)** | Fresh current-spec core sweep: 259/259 files, **65,492/65,492** directives; vendored full tree 65,527/65,616 (four superseded `legacy/exceptions` files only); fetched `WebAssembly/threads` and ran its 13 files **459/459**. Fixed atomics being rejected on unshared memory (only `wait32/64` may trap there), added shared-memory64 atomics/host constructors. `ae-wasm` 173 tests. Evidence `evidence/moonshot03/wasm-sweep-2026-12-19.md`. |
| **Storage / workers (N14)** | `DurableStore` WAL + recovery + compaction in `ae-storage-kv`; quota/LRU eviction (`StorageManager`), Cache API quota, OPFS `list_dir`/`stat`/`size_sync`/`truncate_sync`/`flush_sync`, IndexedDB `clear`/`keys`/`getAllKeys`/cursor `advance`/`delete_current`/`update_current`/upgrade blocking in `ae-storage`; clone transfer + terminate + service lifecycle + worklet close in `ae-workers`. Tests 58 → 74. No IndexedDB/SW WPT adapter yet; streams idlharness sample 107/153. |
| **URL / Encoding / MIME / net (N02)** | URL corpus **4,335/4,335 → 4,338/4,338**; new `url_search_params` **78/78**; new `wpt_encoding` **3,889/3,889**; MIME `mime-types-minimized` **37/37**, `mime-groups` **146/146** (`MimeType::groups`, minimized predicate); fetch 64/64. Real bug fixed: `Url::search_params()` stripped a leading `?` on `??a=b` query. |
| **Media / PDF / GPU leaves (N15)** | Crate tests **46 → 100** (`ae-audio` 20, `ae-codec` 47, `ae-pdf` 12, `ae-webgpu` 8, `ae-webnn` 6, `ae-webrtc` 7): AudioParam automation + `OfflineAudioContext`, 16-bit/Adam7 PNG, JPEG CMYK, WebP ICCP/EXIF, BMP/ICO decoders; PDF xref/object streams/filters + display list/rasterizer; WebGPU validation/limits; WebNN tensors; WebRTC signaling. No WPT media adapters exist yet. Evidence `evidence/moonshot03/media-graphics-2026-12-19.md`. |
| **A11y / DevTools (N17)** | New static WPT accessibility corpus harness: **1,088/1,088** runnable assertions across accname 410, wai-aria 264, html-aam 362, core-aam 8, svg-aam 44 (110 skipped for missing style/shadow harness, 14 unsupported, 35 no-assertion files). Full AccName/AAM fixes (130 unit + 16 aam + 15 accname + 2 corpus tests). `ae-devtools`: broad CDP + WebDriver BiDi surface with 17 protocol tests. |
| **Extensions / SDK / agent (N12/N18/N19)** | Extensions: match patterns, content-script plan/ordering, MV2/MV3 manifest parse/validate, `chrome.storage`, runtime messaging with engine-stamped sender, native messaging framing, DNR domain context matching. SDK: `StoragePartition::set_appearance`, `ViewDelegate` callbacks + reputation gating, all four exports in Python/Swift/Kotlin/TS (parity green; Kotlin uncompiled here). Agent: generation-stamped `NodeRef` actions, scroll-into-view/hit/occlusion, quiescence-gated dispatch, viewport-partitioned diff. 134 tests; `evidence/moonshot03/{extensions,sdk-agent}-2026-12-19.md`. |
| **CSS rendering scale-up (N11)** | Surveyed 14 WPT CSS dirs (92–100 % runnable; failures cluster into unimplemented features). `background-origin`/`background-clip` per-layer boxing fixed (Backgrounds 3 §3.7/§3.8): `css-backgrounds` **270 → 284 pass**. Per-asset natural size (`ImageNaturalSize`, SVG width/height/ratio + `<view>` fragment) and `background-size` rules (Backgrounds 3 §3.9, SVG 2 §7.2/§14.1.2): **284 → 359 pass** (89 pairs). All four committed reftest ratchets 0 regressions. `shape-outside` diagnosed as a layout feature (not attempted). Evidence: `css-scale-2026-12-19.md`. |
| **WPT DOM harness (N01/N09)** | Fresh per-directory baselines (`evidence/wpt-dom-2026-12-19.md`, 29 receipts). Harness fixes: `step_func` `this`, `async_test()` no-arg, `generate_tests`, `EventWatcher`, error formatting, named-frame realm view, fuel escalation + `--fuel`. Nested-document attachment added: `srcdoc`/`src` parsed into real documents, `WindowProxy::attach_nested_document`, `load`, `contentWindow` intrinsics/`location`/`postMessage`/`window.frames`. Jump: ParentNode 240→2,155 pass, Node 795→6,341, Element 1,549→2,170, Document unsupported 496→8. |
| **DOM fixes (N09)** | `dom/ranges` **24,619 → 27,484 pass** (CDATA adoption, CharacterData mutations per §4.10, range endpoint documents, §5.6 setters, live `Selection`). `dom/nodes` full: 371 files, **14,033 subtests — 11,333 pass / 1,690 fail / 28 error / 982 unsupported** (vs 4,217 baseline): PI pseudo-attributes 0→523, `createCDATASection`/`CDATASection`, `Text.wholeText`, `createEvent` table, `compareDocumentPosition` 1,444/1,444, `insertBefore` 40/40, `replaceChild` 50/60, `dom/collections` 55/55, `dom/traversal` 1,579/1,606, MutationObserver records 132/144. Asked hooks landed (`contentDocument` after removal, sync `about:blank` skeleton on insertion, `MessageEvent.data`). Remaining top classes listed (frame URL propagation 1,060; empty-selector error type 101; PI surrogate targets 80; runner perf). |
| **JIT / Test262 (N13/N08)** | Honest full-corpus reruns: tier 0 **52,336/52,336** (was 52,059/52,336 when the enumerability regression hit; root cause was the Moonshot commit's `install_enumerable`/`def_getter` bulk change — reverted for ECMA built-ins, kept for Web IDL; `Iterator` constructor overwrite fixed; typed-array immutable-buffer `[[Set]]` fixed via fast path guard, ECMA-262 §10.4.5.5/§13.15.1). `flags:[async]` runner gate removed (not a compiler limit): CI slice union **1,251 → 1,311/1,328** (tier2 `arguments` 262), only 17 negative parse tests left never-native; module gate (832 cases) documented as needing module compilation path. Two dynamic-import tier-2 bugs fixed (`u32::MAX` sentinel sizing rows per pc → 600 s+/SIGKILL → 1.49 s; exceptions from compiled regions now catchable). Tier-2 full evidence flagged with stale pre-fix rows. |
| **XML / XSLT (N03)** | `ae-xml`/`ae-xslt` tests **83 → 94**; WPT `/xml/xslt` 32/32 XML fixtures parsed, 7/7 static transforms run; added per-doc/lazy `key()` + QName-expanded key names, lazy top-level vars, `format-number` negative subpatterns/currency, Unicode NaN… `Nd` digits & `xsl:number` semantics, `strip-space`/`preserve-space`, named attribute sets (§7.1.4), literal-result namespace/exclusion, attribute-set node copy, namespace undeclaration, HTML PI/void output, `xsl:message terminate=yes`. OASIS corpus not vendored — not run. |
| **Kernel / renderer (N00/P)** | Non-blocking submit/poll API landed (`evidence/moonshot03/ASYNC-IPC-API.md`): `submit_load/eval/hit_test/focusables/visible_text/pointer/key/ime/scroll` → `RequestId`; `try_poll`/`poll_deadline(now)`/`cancel_request` → `Settled`; 8 scenarios pass (`two-sites`, `script-mutation`, `suspend`, `terminate`, `version-mismatch`, `interaction`, `async`, `legacy-handshake`). Fixed `wait_for` dropping `try_poll` outcomes (deadline timeouts), frame-reply routing, stale-nav settling; `HEADER_BYTES` 64→172 for 8 damage rects (panic on second rect); ring resized on extent change, failed publish degrades to chunks; view destroy on swap prevents 4 MB/nav Page leak; ~70 % child CPU from child raster now real. `suspend` scroll cost 380 ms noted. |
| **Rune host (H→U)** | IME over a live page via real `NSTextInputClient` (marked text/compose/commit/cancel receipts), fullscreen enter/exit with surface re-bind, cross-window tab move keeping view/generation and edits, operator strip from host events. VoiceOver cursor still permission-blocked; 446/446 earlier checks (pacing/IME/fullscreen/cross-window runs predate session loss). |
| **Shell / reference host (M1)** | `P-M2PATCH` applied: shadow `view.embed()` sites in `interactive/mod.rs` **47 → 37**; hit test, lookups, focusables, visible text, pointer/key/IME/click/scroll/activation routed to child via submit/poll. Async host loop (pending table, `poll_requests` each tick, stale re-submit, cancel on teardown). Parent-side **resource broker** (`interactive/broker.rs`) inlines stylesheets/scripts/modules/images and a fetch/append shim so the renderer stays without ambient file/network access — the temporary `(allow file-read*)`/`(allow network*)` Seatbelt loosening was reverted (ae-sandbox 6/6). `stale_frame` negative now PASSES. Replay journey: `dom` trace event wire (`FrameRejected` → `frame_rejected`), child-death polling, crash step. Window GUI run blocked by `NSWindow windowNumber == 0` (environmental; `screencapture` also fails). Also fixed after the lane checkpoint: the broker shim JS had syntax errors (`Promise.resolve` object brace, `Node.prototype.appendChild` brace, `sweep` closure) that stopped it executing; inline scripts now scan runtime URLs and style/image fetches are bounded so `background-size` processing and app-script URLs do not bulk up the commit; the child drains dynamic scripts after input mutations (`Page::mutate`); `progressive_shell` is 9/9 and the headless eight-step replay is 8/8 (`bfcache:true`) with BFCache snapshots taken from the child DOM including form values. The window replay's remaining 3 step failures (1/3/8) are `NSWindow windowNumber == 0` in the dead GUI session. |

### Current gate state

- Full `cargo xtask verify` has not been re-run on the resumed tree yet; targeted gates run
  by the integrator:
  - `cargo fmt --all -- --check` clean.
  - `ae-shell`: lib **71/71** (10 repeated parallel runs green), bin **25/25**, integration
    suites all green — `chrome_render` 2, `cli` 4 (3 ignored), `cpu_waste_regression` 8,
    `host_page` 5, `interactive_input` 23, `mac_input_journeys` 6, `network_session` 2,
    `perf_and_recovery` 2, `preview_cpu_journeys` 2 (4 ignored), `progressive_shell` 9,
    `reliability_stress` 1.
  - `ae-ipc` 6/6, `ae-kernel` 17/17, `ae-runtime` 135/135 lib tests.
- Per-crate gates reported by lanes: `ae-sandbox` 6/6, `ae-dom` 180, `ae-js-vm` 497,
  `ae-testing` 191, `ae-wasm` 173, `ae-jit`/`ae-codegen`/`ae-jit-masm` all green,
  `ae-a11y` 130+16+15+2, `ae-devtools` 17, `ae-extensions`/`ae-embed`/`ae-embed-ffi`/`ae-agent` 134,
  `ae-url`/`ae-encoding`/`ae-net` corpus suites green, `ae-xml`/`ae-xslt` 94.
- Integrator fixes while closing the shell lane: `ae-ipc::Wire` now compacts consumed bytes
  instead of letting them trip the `MAX_MESSAGE_BYTES` guard during chunked first frames;
  kernel frame reads use the request deadline instead of a 200 ms cliff; `ae-runtime`
  `elementFromPoint`/`getBoundingClientRect` apply CSS transforms and document scroll; hit
  resolution uses the child's element identity before host shadow geometry; password values
  are not serialized into snapshot HTML; ring slots are re-attached on extent changes
  instead of reusing stale geometry; broker local-file fetches are synchronous while HTTP
  image inboxing stays off the commit path; `progressive_shell`'s scripted test server clears
  inherited non-blocking mode; CPU-trace timing tests pin timestamps instead of sleeping.
- Shell replay: headless eight-step replay 8/8 (`bfcache:true`); `--ipc-worker` replay was
  retired because the child-authoritative shell needs a real renderer document worker (the
  kernel's document-free IPC stub remains for kernel protocol tests only). Replay tests now
  use the real sandboxed renderer.
- Known open items: `ae-shell` GUI env `windowNumber == 0`, `dom/nodes` fail classes listed
  above, `shape-outside`, OASIS XSLT not vendored, WPT media adapters absent, Linux
  arm64/Wayland untouched, full workspace `cargo xtask verify` pending.

## Node B — baseline (complete)

BASE `bf724ff7aee70f3e89383fc40b6f97d4cab926b4` on `main`, all `preview/*`
branches `ahead=0`. Rune pinned at `4c14c01bdb1f54414f6956e2702d1a62677fbc49`
(MIT). Conditions, corpus pins, toolchain and the unreconciled work list are in
[`evidence/moonshot03/BASELINE.md`](../evidence/moonshot03/BASELINE.md); the
frozen measurement format is
[`evidence/moonshot03/TRACE-FORMAT.md`](../evidence/moonshot03/TRACE-FORMAT.md).

The measurement that shapes the milestone, from
[`evidence/moonshot03/reference-probe.sh`](../evidence/moonshot03/reference-probe.sh)
(reference host, page animating every 16 ms):

```
host=34.5  child=0.0  child=0.0
host=33.3  child=0.0  child=0.0
host=33.5  child=0.0  child=0.0
```

Two sandboxed `ae-renderer` children exist, answer control messages and burn
0.0 % CPU while the trusted host does all the page work. Cold start 1 496–2 441 ms
(debug), idle 0.0 %, RSS 232 MB.

## Node C — host contracts (landed, version 2)

`ae_embed::host` with a compile-and-run consumer, 30 contract tests and a C ABI
round trip. `Host` never exposes `Embed`, `WebView` or a document reference.
Contract version 2, ABI version 3; every binding surface carries the new
`CONTRACT_ERROR` status and both version constants, enforced by
`bindings/check.py`, which `xtask verify` now runs.

Version 2 closes the eight gaps the Rune controls owner hit, with an
independent review that found sixteen more defects now fixed: a typed, idempotent
renderer-loss state with `recover_view` and a preserved suspension, atomic
surface-bind failures, typed history exhaustion, a `tick` outcome that reports
whether work ran, explicit empty commits, `navigate_with_scripts`, stale/revoked
predicates, an event serial so `evaluate_now` stops draining the queue,
accessible handles with live targets, and a frame-request producer. A lease
epoch keeps a pre-recovery lease from decrementing a live frame that reused its
ID.

What is real versus shaped is listed by the owner and repeated in the module
docs: partitions, revocation, command/event settling, surface state machine,
frame validation and leases, capture/IME ownership, prompt ownership and the
diagnostic counters are tested behaviour. Navigation is still in-process, one
owner per document is advisory (`DocumentOwner::Renderer(pid)`, nothing watches
the PID), `evaluate`/`tick` are synchronous on the UI thread, and
`frame_misses`/`copies` are counted but never incremented yet.

Evidence: `cargo test -p ae-embed -p ae-embed-ffi` — 38 + 30 + 8 pass;
`cargo run -p xtask -- ledger` — `ae-embed` 0/0, `ae-embed-ffi` 7/7, no
violations; `python3 bindings/check.py` — all five surfaces agree on ABI 2 and
contract 1.

## Node H — Rune host feasibility (complete, passes)

`apps/aux-rune/` is an isolated workspace with Rune locked at the pin and
`ae-embed` as its only engine entry point (boundary check green both ways).

- 1.99.0 builds and lints the pin clean; 1.99.1 verified and unused.
- Reduced Mac feature set keeps Metal, accessibility, menus, text editing and
  hosting for −5.2 % binary with no third-party crate leaving the graph.
- 100 attach / resize / hide / restore / detach cycles at 1.0, 1.5 and 2.0:
  **5 239/5 239 checks, 0 failures**, overlay cutout, modal hiding, hit-test
  gating and responder handoff correct every cycle, no surviving views or
  layers, footprint flat over the second half.
- **Decision: NativeView passes; the LayerHost/AppKit-window alternative is not
  needed at this pin.** Residual unmeasured: VoiceOver end-to-end, fullscreen,
  cross-window tab moves, IME.

Evidence: `apps/aux-rune/README.md`, `apps/aux-rune/evidence/*.csv`.

## Rendering queue rows 3 (complete)

`css-display` is 226/226 and `css-shadow` is 114/114 reftests with 407/407
subtests; the `slotted-text-with-flex` declarative-shadow timing error is gone.
`css-color` remains 318/321 with two upstream reference flaws and one
mismatch-skip. Per-case ratchets show 0 regressions in all four suites.

Evidence: [`css-shadow-closure.md`](../evidence/moonshot03/css-shadow-closure.md),
[`shadow-has-slotted-rebaseline.md`](../evidence/moonshot03/shadow-has-slotted-rebaseline.md),
refreshed receipts under [`evidence/reftests/`](../evidence/reftests/).

One corpus file diverges from the WPT pin on purpose: the
`run-in-replaced-001` reference omitted the leading text the test itself
contains. Chrome and Firefox fail that pair too; the reasoning is in the
roadmap rendering row. Provisioning verifies the corpus commit, not file hashes,
so a fresh clone needs the same one-line edit.

## Instrumentation now real

`cpu_trace` is `aux-engine/cpu-trace@2`: refresh rate and its source, expected
and presented frames, present intervals, on-time frames and percentage, missed
120 Hz frames, input and step latency percentiles split by chrome or page, and
the provenance and tolerance fields. `@1` keys keep their names and meanings.
`qualify.py` fails loudly instead of emitting `null` when a producer and
consumer disagree; `test_qualify.py` is 16/16 including the contradictory cases.
A measurement-slot lock (`tools/compat/ms03/lock.py`) is held for a whole run
and reclaimed if a holder dies, so a rebuild cannot land mid-measurement.

## Live-window replay (row 5)

All eight canonical steps now run through posted `NSEvent`s on the real AppKit
pump with a verdict per step and per click, focus and accessibility record; a
failing run exits 1. Injection is calibrated (`posted` vs `read_back`, zero
offset) so a coordinate regression shows as a failure. The acceptance run is
all eight steps green with hit tests agreeing to the accessibility bounds at
0.00 px across six landmarks, a ring for keyboard focus and none for pointer
focus, a replaced crashed child with a surviving sibling, and BFCache restore.
Frame p50 118 µs, zero dropped at 120 Hz, RSS start/end/peak recorded.

Root and child panes now present child frames (`source=child`, child at
~70 % of tree CPU), and the receipt prints `source=` plus `child_frames_consumed`
per tab. What it still does not establish is presented-pixel pacing: focus
rings, caret and selection are measured on the shadow raster, and
`frames_presented` is an upload count, not scanout. Details and limits:
[`live-window-replay.md`](../evidence/moonshot03/live-window-replay.md).

## Rune controls (`U`, first tranche)

`apps/aux-rune` holds real `Host` views, one per pane with an explicit
binding generation invalidated before reuse; tabs, back/forward/reload/stop and
recovery derive from host events only. Pending typed text is kept apart from the
committed origin, which comes from `nav.committed` alone and is restored on
failure. Four live runs at 446/446 after the third tranche (415/415 in the first): background detach with the document
and its realm still evaluating, surface generation advanced on reattach with the
pre-detach frame rejected, renderer loss and revoked views each recovering on a
fresh view with stale frames rejected, 121+ idle frames with zero paints.
13 headless model tests. A real bug was found and fixed: Rune moves its own
focus while AppKit's responder stayed on the page, so typing leaked into the
page; the app hands the responder back.

## Independent verdict after extraction (C pair `ef5c195c` / `aa6e89cc`)

The verification owner re-baselined on a post-extraction pair with the slot held
and conditions asserted. Read it as a correction of the previous figures:

- The earlier post-extraction numbers flattered the tree. They presented one
  frame and then stopped, so scheduling slack looked fixed and `duplicate_commit`
  "passed" only because nothing was left to duplicate. On the current pair the
  host blocks again at +2.2 s and duplicates are back.
- `frozen_page`: the page now keeps presenting while chrome is blocked (real
  progress) but the chrome echo is 72.6 ms, so the row still fails.
- `early_exit` passes, and the forced-kill variant still fires.
- Startup 941 ms median / 1 095 p95; cold paint p95 1 452 ms and warm 343 ms both
  stay inside their gates while getting worse.

## Input over the boundary (engine side)

`Eval`, `HitTest`, `Focusables`, `VisibleText`, `Pointer`, `Key` and `Ime` now
cross the socket with typed replies, each carrying `(view, nav)` and checked
twice — the kernel refuses before the write (`Stale`, `why_stale=guarded-before-send`)
and the child re-checks on arrival (`StaleGeneration`, `why_stale=child-rejected`),
so a refused command never touches the document. Hit testing uses the runtime's
own `elementFromPoint`, so flat tree, clipping and transforms are the engine's
rather than a parallel implementation, and a mutating command answers `painted`
plus a frame so the host presents the result instead of re-asking.

Proof on a real sandboxed child (`evidence/moonshot03/P-interaction.jsonl`): the
hit at (60,30) resolves `input#q` with bounds, focus stops are `input#q` then
`a#go`, keys and an IME commit produce `"ok日"`, the page's own click listener
runs, reload moves to nav 2, and an older generation is refused with
`frame_misses=1`.

The guard is tested engine-side (`a_superseded_generation_is_rejected_before_send`,
`a_second_commit_for_one_navigation_is_a_duplicate`), but both detectors read
host output, so they flip only once the host patch is applied — the surface
identity and child-frame fixes it waited on have landed, so it is ready to
apply at the top of the resume list.

The shadow inventory is written down by file and function: 62 functions still
touch `frame.view.embed()`, and five areas genuinely stay until they get their
own message (selection/clipboard ranges, form activation, accessibility
stitching, history/location intent, animation scheduling, BFCache snapshots).

## Rune pane now measures better than the reference pump

Third controls tranche, on the pane: presentation is request-driven and gated
(one request in flight, page clock paced to the resolved refresh, floored at
60 Hz because the pane is CPU-presented), OS events are stamped on arrival, and
the idle window asserts zero paints *and* zero requests with the surface still
bound. Accessibility publishes a real tree through the systems AX API, rebuilt
once per commit.

| Metric | Before | Now |
| --- | --- | --- |
| on-time at the budget | 77 % | **93–97 %** over four runs |
| p50 present interval | 10.1 ms | **11.0 ms** against a 16.7 ms budget |
| page input → frame | unmeasured | **p50 7.9 ms** |
| chrome input → frame | unmeasured | **p50 0.2–0.5 ms, p99 0.5 ms** |
| idle paints / requests | 0 / unmeasured | **0 / 0** |

Careful with the comparison: these are a 60 Hz CPU budget, while the reference
pump's 0.14 % is measured against 8.33 ms. The pane's own AX tree reads back
correctly (`document`, `heading level=1`, `button`, `list` with `listitem`
children, names and descriptions, 3 builds for 3 commits), but the cursor could
not be driven because neither `osascript` nor `cliclick` holds Accessibility on
this machine — so VoiceOver is API-level only, stated as such.

## Where M1 actually stands

| M1 exit line | State |
| --- | --- |
| Page runs in the assigned child on both hosts | **no (correction)** — historical entry overstated Rune status; the Rune app contains no renderer process, and the reference host still retains a host copy of each page. See [roadmap/README.md](roadmap/README.md) and [STATUS.md](STATUS.md). |
| Two sites with independently verifiable child PIDs | **yes** on the reference host (`pixels_tab=0/1 … renderer_pid=` distinct); Rune panes are separate views in one host |
| One blocked or failed page leaves the other page and chrome responsive | **partially** — the page keeps presenting while chrome is blocked, but the chrome echo is 72.6 ms and UI p95 is 86 ms, so the ≤50 ms line fails |
| Navigation, keyboard, focus, recovery, visible motion | **yes**, 8/8 steps with a verdict each |
| 100 attachment cycles | **yes** — 100/100, 0 host errors, 0 rejected frames, balanced counters, 0 surviving layers |
| Process and frame trace | **yes**, frozen format |
| A short Mac recording | **not made** |

Root load failures are fixed (the ring was reused at a stale slot size; it is now re-sized on extent change and a failed publish degrades to the chunk path rather than killing the child). The crash step's `unknown renderer process` is fixed (a reaped pid stayed in the site table; `assign` now respawns). `child_load_failures` is 0 and `pixel_sources=child:1` on a full run.

## Open gates

| Gate | State | Owner |
| --- | --- | --- |
| Page execution inside the assigned child | **done** — child parses, owns the DOM, runs JS, styles, lays out, paints, rasterizes; parent validates and presents. Root loads land (`child_load_failures=0`, `pixel_sources=child:1`); frames travel through a sealed shm ring with child-computed damage | P |
| Reference host wired to the contract | **done** — `ae_shell` drives `Host` end to end; 8/8 live replay steps pass with per-step verdicts | shell |
| `ae-appkit` unsafe budget | re-baselined 29 → 37 blocks with a justification; audit 0 violations | integrator |
| Per-tab surface generations collide | **fixed** — layer table keys `(SurfaceView, SurfaceGeneration)`; 12/12 endurance tabs stay open | shell |
| Window draws the parent shadow instead of child frames | **fixed** — presents consume child frames for the committed document/generation/scroll; focus rings, caret and selection still measure on the shadow until input moves over IPC | shell |
| 100 attach/detach cycles | **done** — 100/100, 0 host errors, 0 rejected frames, 0 surviving layers | shell |
| ≥99 % on-time 60 Hz (reference host) | **fails**: 0.14 % (scroll), 0.0 % (caret), unchanged while expected frames rose ~8 % | D |
| ≤50 ms input-to-visible (reference host) | **fails**: UI p95 86.3 ms (7/30 trials ≤ 50 ms); page p50 15.8 / p95 64.3 ms. Synchronous child round trip on the UI thread | P, D |
| Four negative detectors | 1/5 green (`early_exit`); stale frame, frozen page, ignored input, duplicate commit stay red — the guard tests exist engine-side, the host side needs the M2 patch | P |
| `frames_presented` is an upload count, not scanout | measured; no scanout confirmation exists | D + P |
| Endurance (12 tabs, 1 h, ≥100 ops, 10 % drift) | 12 tabs stay open; drift was 64 % from a per-load `Page` leak; view-destroy fix cut the per-navigation cost from ~4 MB to 1.3–1.7 MB, plateau unproven | P |
| Rune host gaps | IME composition, fullscreen, cross-window tab move, VoiceOver cursor (permission-blocked) unmeasured; host paints the semantic tree because the engine has no rasterizer | U |
| `html/dom/idlharness` | fixed — instruction fuel raised; a real GC bug in `JSON.stringify` fixed with a regression test; 1102/2888 pass, 1785 member-level failures, 8 min 16 s | J/ae-testing |
| XHTML `<style>` keeps its `<![CDATA[` markers | whole sheet dropped instead of one rule; affects `t31` mismatch work | N04 owner |
| Mac recording of the two-site demo | **not made** | integrator |

## What Robert can test now

```
cargo build -p ae-shell -p ae-renderer
./target/debug/ae-shell replay --surface macos --window         # 8/8 steps, real posted events, child frames
./target/debug/ae-shell replay --surface macos --window --json  # same as a machine document
cd apps/aux-rune && cargo run --release                         # Rune window, two live tabs, real frames
./target/debug/wpt_reftest_runner --corpus-root .corpora/wpt --tests .corpora/wpt/css/css-color --out /tmp/color.json
python3 bindings/check.py                                       # ABI 3 / contract 2 parity
```

## Parked — resume list

Ordered by what blocks M1's last lines and then M2:

1. **Chrome stays responsive under a blocked page.** UI-to-visible p95 is 86 ms
   (7/30 trials ≤ 50 ms); the child round trip is synchronous on the UI thread.
   That is the single change that moves both `input-load` and `frozen_page`.
2. **Stale-frame detector.** Three frames were presented after `SIGKILL` with
   no rejection notice; the host must notice the exit (the kernel reports it
   once now) and reject anything stamped for the dead generation.
3. **Apply `P-M2-PATCH.md`** to route hit testing, focusables, visible text,
   typing, keys, IME and eval to the child, so the shadow document shrinks from
   62 functions to five areas (selection/clipboard, form activation, a11y
   stitching, history intent, animation scheduling).
4. **The Mac recording** of the two-site demo on both hosts, and one run showing
   the same controlled page in Rune and in the reference host side by side.
5. **Footprint drift** in the endurance gate: the view-destroy fix cut the
   per-navigation cost from ~4 MB to 1.3–1.7 MB; whether it plateaus inside 10 %
   over an hour is unproven.
6. **Rune host gaps**: IME composition over a live page, fullscreen,
   cross-window tab moves, VoiceOver cursor (permission-blocked on this Mac),
   and the engine-side rasterizer (the host currently paints the semantic tree).

## Next assignments (superseded by the park)

U (browser controls on the H adapter) can start. P continues extraction and
must produce the six proofs before M1. Q finishes the trace keys and the slot
lock. The integrator re-baselines the appkit ledger, lands the reference-host
wiring and commits the first integrated slice.
