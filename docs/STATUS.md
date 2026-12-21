# Current integration status

Aux Engine is experimental. This report covers the December 14, 2026
rendering, Web API and compatibility work on top of
[the JavaScript integration checkpoint](https://github.com/robzilla1738/aux-engine/commit/2e98f364ebbc2a653c6216d6254f1e7de5ea2465).
Each result describes a particular build and workload. Only the foundation
node (N00) has passed its acceptance review.

| Area | Latest recorded result | Limits |
| --- | --- | --- |
| [Workspace](#checkout-and-verification) | 4,971 tests passed / 0 failed / 13 ignored on Linux x86-64 current integrated main (194 binaries + 53 doc-test groups, all `cargo xtask verify` gates green) | Linux x86-64 green; macOS arm64 build + Clippy pass, workspace tests blocked on this host by unreachable `MTLCompilerService`; Linux arm64 cross-check/QEMU only, native unmeasured. |
| [CSS rendering](#measured-rendering) | 677 of 678 reference pairs passed, including 676 exact matches; WPT `css-shapes` **245/245** | Four CSS ratchet directories plus complete `css/css-shapes`. |
| [JavaScript interpreter](#full-test262-run) | 52,336 of 52,336 runnable Test262 cases passed | Tier 0 only. Excludes staging and fixtures. |
| [JavaScript compilers](#javascript-call-optimization) | 1,050 of 1,328 cases ran native code in at least one tier | Nine Test262 directories. A compiled callback can count even if its caller runs in the interpreter. |
| [Live sites](#live-site-rendering-breadth) | 80/100 meaningful, 68/100 recognizable, 63/100 both widths, 48/100 Strong (`>=80`, `10/20` priority) on `63f3e5bc8` (`moonshot02-rc2`) | Chrome 160.0.8195.7 oracle; 74/100 native `v3-strict` (`74/89 = 83.1%` reachable, `16/20` priority, 0 crashes, 0 timeouts; 5/5 historical probes PASS). See [MOONSHOT-02-REPORT.md](MOONSHOT-02-REPORT.md) and [RESEARCH-PREVIEW-STATUS.md](RESEARCH-PREVIEW-STATUS.md). |
| [Interactive shell & macOS CPU](#interactive-shell-and-multi-surface-replay) | Native macOS Preview app: `withaux.com` **`74.75% -> 0.015%`** CPU (`-99.98%`), reduced trigger `97.60% -> 7.21%`, hidden/minimized `0.016%`, 10-min 276-cycle soak `0` crashes | Alternating 3×60s Node Q qualification (`d234bc14e` vs `714cf8c91`). See [CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md). |

See the [roadmap](ROADMAP-EXECUTION-GRAPH.md#current-work-queue) for next
steps and the [node states](#node-states) for outstanding review gates.
Other sections cover [WebCrypto](#webcrypto-on-cryptosubtle),
[heap safety](#javascript-heap-and-native-callbacks),
[resource loading](#offline-and-network-rendering),
[CSSOM](#cssom-and-hit-testing) and [agent APIs](#agent-native-engine-primitives).

### December 19–20 resumed wave (after `37cdbae58`)

Parallel lanes closed the parked list and the roadmap's open lines; details and
receipts are in [MOONSHOT-03-STATUS.md](MOONSHOT-03-STATUS.md#resumed-wave-2026-12-1920-after-37cdbae58)
and `evidence/moonshot03/`. Highlights:

- **Wasm (N16)**: current-spec core **65,492/65,492** (259 files); `WebAssembly/threads`
  13 files **459/459**; atomics on unshared memory no longer rejected (only wait traps).
- **Test262 / JIT (N08/N13)**: tier 0 restored to **52,336/52,336** after fixing a
  built-in enumerability regression introduced by the Moonshot commit (ECMA built-ins
  non-enumerable; Web IDL members enumerable); typed-array immutable-buffer `[[Set]]`
  fixed; async runner gate removed → nine-suite native union **1,311/1,328**
  (never-native 17, all parse-phase negatives); two tier-2 dynamic-import bugs fixed
  (`u32::MAX` sentinel in planner liveness; native throws inside regions now catchable).
- **CSS**: `css-backgrounds` reftests **270 → 359 pass** (per-layer origin/clip boxes;
  SVG natural size + `background-size` rules); four committed ratchets still 0
  regressions (677/678 recursive pairs).
- **WPT DOM**: fresh baselines in `evidence/wpt-dom-2026-12-19.md`; harness fixes
  (`step_func` this, `async_test()`, `generate_tests`, `EventWatcher`, nested-document
  attachment). `dom/ranges` **24,619 → 27,484 pass**; `dom/nodes` full 371 files
  **14,033 subtests: 11,333 pass / 1,690 fail / 28 error / 982 unsupported** (from
  4,217 baseline); `dom/collections` 55/55; `dom/traversal` 1,579/1,606.
- **URL / Encoding / MIME**: URL corpus **4,338/4,338**; WPT URLSearchParams **78/78**;
  WPT Encoding **3,889/3,889**; MIME minimized 37/37 + groups 146/146; `Url::search_params`
  `??` query bug fixed.
- **A11y / DevTools**: static WPT accessibility assertions **1,088/1,088** across five
  corpora (accname/wai-aria/html-aam/core-aam/svg-aam; 110 skipped for missing harness);
  CDP + BiDi surface with 17 protocol tests.
- **Storage / workers / net / media / extensions / SDK / agent / XML/XSLT**: durable WAL
  store + recovery/compaction, quota/LRU, Cache/OPFS/IDB additions, worker clone
  transfer/lifecycle; crate tests 46 → 100 for media leaves, 83 → 94 XML/XSLT;
  extensions match patterns/manifests/storage/messaging/DNR; SDK delegate contracts
  and binding exports; agent action model.
- **Renderer/kernel/host**: non-blocking submit/poll IPC (`ASYNC-IPC-API.md`); parent-side
  resource broker so the sandbox stays deny-by-default; shadow API 47 → 37 call sites;
  8 child proofs green; `stale_frame` negative passes; `progressive_shell` 9/9;
  headless eight-step replay 8/8 with BFCache from the child DOM. Fixed after the lane
  checkpoint: IPC wire buffer compaction (chunked first frames no longer trip the message
  cap), request-deadline frame reads, child-first hit resolution, CSS transforms and
  document scroll in `elementFromPoint`/`getBoundingClientRect`, password snapshot
  redaction, ring re-attach on extent change, and deterministic scripted/CPU-trace test
  timing. `ae-shell` lib 71/71 (10 parallel runs), bin 25/25 and all integration suites
  pass; `ae-ipc` 6/6, `ae-kernel` 17/17, `ae-runtime` 135/135 lib tests pass; fmt clean.
- Open: window replay steps blocked by `NSWindow windowNumber == 0` in the dead GUI
  session; `shape-outside`; Linux arm64/Wayland; full `cargo xtask verify` pending on
  this tree; DOM remaining classes listed in `evidence/moonshot03/`.

### December 20–21 Moonshot 04 wave (local `main`, pushed to GitHub)

Integrated waves on top of `c9ea729c5` combine five swarm lanes with
follow-up conformance/portability work; full gate details and honest open gaps
are in [MOONSHOT-04-STATUS.md](MOONSHOT-04-STATUS.md),
[integrator-2026-12-20.md](../evidence/moonshot04/integrator-2026-12-20.md),
and [integrator-2026-12-21.md](../evidence/moonshot04/integrator-2026-12-21.md).

- **Linux x86-64 `cargo xtask verify`**: EXIT 0, all gates passed (provision,
  fmt, build, workspace Clippy, workspace tests, specgen, corpus smokes, parse
  audits, oracle smoke, fuzz compile, cargo-deny, unsafe ledger 0 violations,
  Oxlint 0/0, WPT exclusions, binding parity) through HTML lane integration:
  **5,035 passed, 0 failed, 13 ignored** across 209 test binaries and 53
  doc-test groups (262 result groups); log
  `evidence/moonshot04/verify-linux-x86_64-2026-12-21.log`, sha256
  `c816aafa6f0789de8428820df91febd869e8c344724a19ddea14929d0494c889`.
  GitHub Actions native **Verify (Linux x86-64)**, **Verify (Linux arm64)**,
  **Verify (macOS arm64)**, **Miri Strict Provenance**, and both **Pinned
  corpora & reference oracles** jobs all passed on run `50860558887` at
  `1b9b64926` (Linux x86 job `156981168478`, Linux arm64 `156981168744`,
  macOS arm64 `156981168689`, Miri `156981168076`). Earlier run `50851689238`
  on `df96f60cb` also completed all-success, and Miri passed after the
  strict-provenance `MAP_FAILED` fix (`8b3e7b0a5`).
  On macOS arm64 locally, build and workspace Clippy passed, then workspace
  tests stopped at `ae-compositor`'s `metal_offscreen_frame_matches_the_gpu_hal_triangle`
  because this host's user launchd domain is unreachable
  (`MTLCompilerService` XPC lookup error 141 `Reentrancy avoided`); full macOS
  verify is not claimed green on this host.
- **CSS Shapes + ratchets**: WPT `css-shapes` **30/245 → 164/245 → 245/245
  pass, 0 fail/error/skip** with real `path()`/`shape()` flattening,
  shape-image `url()`/linear-gradient alpha masks + `shape-image-threshold`,
  vertical/sideways writing-mode layout/paint, shaped-float wrapping/RTL
  fragmentation, positioned float paint layers, preload-link load events, ICC
  D50→D65 adaptation, and viewport-clipped screenshots. Four ratchets hold
  **677/678 recursive pairs, 676 pixel-identical, 0 fail, 1 skip** (`css-color`
  320/321, `css-display` 226/226, `css-nesting` 17/17, `css-shadow` 114/114).
- **WPT IDL/DOM/XSLT**: 14-file idlharness **1,496/620/39 → 1,895/221/39 →
  1,955/161/39 → 1,969/147/39 → 1,977/139/39** (+481 pass over baseline);
  `html/dom/idlharness` **1,102/1,785/1 → 1,501/1,386/1 → 1,691/1,196/1 →
  2,519/368/1** (+1,417 pass over baseline; 0 PASS→FAIL regressions in the
  HTML wave); URL 77/0, uievents 146/0, geometry 158/0/39, selection-api 65/14.
  Added XPath 1.0 evaluator/DOM XPath interfaces, constraint validation/
  ValidityState, event-handler attributes/interface enumerability, token-list/
  reflected attributes, and real `XSLTProcessor` over `ae-xslt`.
- **HTML surface wave**: 18 implementation commits from `m04c/html` add real
  HTML tables (implicit `tbody`, live row/cell collections, section APIs),
  dialog state, `Origin`/`Origin.from`, HTML event interfaces, Canvas 2D/
  TextMetrics/OffscreenCanvas/ImageBitmap/PNG, form labels/selection/choice/
  meter/progress, media tracks/cues, option/all/radio collections,
  `DOMStringList`, Web Storage surfaces, Navigator/plugins/UserActivation/
  External, Document metadata/collections/markup/streaming insertion,
  Element/ShadowRoot/HTMLElement insertion APIs, Window globals/BarProp/
  operations, `DataTransfer`/`DragEvent`, and marquee state. Fresh
  `html/dom/idlharness` **1,691/1,196/1 → 2,519/368/1** (+828 pass, 0
  PASS→FAIL regressions, 0 errors); `ae-dom` 184 lib, `ae-runtime` 137 lib + 59
  new integration tests; receipt `evidence/moonshot04/idl-4-2026-12-21.md`.
- **A11y**: static WPT accessibility runnable assertions **1,088/1,088 →
  1,188/1,188** (+100; 7 skipped, 18 unsupported documented).
- **Networking**: `ae-net` lib **179 → 206 → 230**; fresh URL 4,338/4,338,
  URLSearchParams 78/78, Encoding 3,889/3,889, Fetch 64/64; RFC 9111/5861
  cache, byte-range parsing/206 partial-content combining and cached range
  serving, async stale-while-revalidate, HSTS canonicalization, RFC 6265bis
  cookies/CHIPS/SameSite policy, CSP/CORS/HSTS, H2/H3 settings fixes.
- **Host/security**: protocol v4 accessibility IPC + protocol v5
  child-authoritative state/input/selection/geometry/history/animation/raster
  routing; direct shadow `.embed()` call sites in `interactive/mod.rs`
  **40 → 32 → 1** (only the `with_root_document` compatibility seam; 8
  documented `.embed_mut()` mirror sites remain). Integrator fixes close the
  baseline Clippy failure, selection/message runtime tests (61/61
  `dom_bridge`), Linux IPC ABI (`SCM_RIGHTS` 6/6 Linux, 7/7 macOS), SATB p99
  515.67 µs → 31.8 µs, renderer HTTP layout network isolation, Tier 0
  `ae-audio`, WPT-prelude Oxlint (0/0), declared corpus-patch provisioning for
  CI, glyph-snap goldens, a latched deterministic progressive-shell fixture
  (serialized within its binary to remove CI scheduler contention), the
  broker's stray `setTimeout(sweep, 0)` timer, a race-safe h2 loopback test,
  the `MessageChannel`/`Document.cookie` native-ID collision fix (`7b0dda764`),
  and a selection-capable guard for renderer/host `setSelectionRange` calls
  (`1b9b64926`).
- Open: native Linux arm64/Wayland, macOS gate on a healthy login session/CI,
  full WPT/testdriver harness with browser oracles, full Test262 four tiers,
  10,000-site/300-app corpus, pinned perf lab, remaining HTML/DOM API/IDL
  gaps (368 idlharness failures, mainly EventSource/Navigation/Workers/
  Sanitizer/ElementInternals/CloseWatcher plus partial Canvas/media/forms
  edges), non-`with_root_document` shadow mirrors, and documented networking/
  a11y edge gaps.

### December 17 Moonshot 03 M1 slice (`2b35a9270`)

`cargo xtask verify` passed on macOS arm64 (`rustc 1.99.0`) at
`2b35a9270`: provision, fmt, build, workspace Clippy `-D warnings`, the whole
workspace test run, `ae-specgen` determinism, the corpus smokes, parse audits,
oracle smoke, fuzz-target compilation, `cargo-deny`, the unsafe-ledger audit at
0 violations, Oxlint at 0 warnings/0 errors, and the new cross-language
`bindings/check.py` parity gate.

The engine-side page boundary is real: the sandboxed `ae-renderer` child parses,
owns the DOM, runs the page's JavaScript, styles, lays out, paints and rasterizes,
then ships damage-bounded chunks, while the parent only validates generations,
reassembles and presents. Five of the six child proofs are green with PIDs on
both sides, including `SIGSTOP` of a disposable child with zero-latency chrome
typing and a surviving sibling, and one crash report with a fresh-navigation
restore that rejects the pre-crash frame. The parent keeps the in-process
document as an explicitly labelled shadow for the queries M1 does not route over
IPC yet. Details: [MOONSHOT-03-STATUS.md](MOONSHOT-03-STATUS.md).

`ae-embed` carries the host contract at version 2 (C ABI 3); `apps/aux-rune`
hosts the pinned Rune `NativeView` and its browser controls; the AppKit reference
host replays all eight journey steps through posted events with per-step
verdicts.

M1 close-out at `b3fefcb31` (pushed, parked 2026-12-18): presents consume the
child's frames (`source=child`, child at ~70 % of tree CPU); layers are keyed by
view and generation so two tabs can bind generation 1 (12/12 endurance tabs);
100/100 attach/detach cycles pass with zero surviving layers; frames travel
through a sealed shared-memory ring with child-computed damage (`ae-ipc` ledger
re-baselined 1 -> 21 with proofs); root loads and the crash step pass
(`child_load_failures=0`). Input (`Eval`, `HitTest`, `Focusables`,
`VisibleText`, `Pointer`, `Key`, `Ime`) crosses the boundary with stale
generations refused on both sides. Still open for M1: chrome responsiveness
under a blocked page (UI p95 86 ms), the stale-frame detector, the host input
patch, and the Mac recording. Rune panes pace at 93-97 % on a 60 Hz budget with
11 ms p50 and 7.9 ms page input latency; Test262 native coverage is 1251 of
1328; `html/dom/idlharness` runs to completion after fixing a real
`JSON.stringify` GC bug. Full list: `docs/MOONSHOT-03-STATUS.md`. Rendering: `css-color` 320/321, `css-display` 226/226, `css-shadow`
114/114 reftests and 834/834 testharness subtests with no failures and one
`rel=mismatch` skip — 677/678 recursive pairs, 676 pixel-identical. Test262
native coverage 1050 -> 1246 of 1328 with tier 0 held at 1328/1328.

## Checkout and verification

Run commands from the repository root. The engine builds independently of
the Aux browser. See the [setup instructions](../README.md#run-locally)
for tool versions and a render check. The [pinned corpora](../corpus-pins.toml)
live in `.corpora/` by default.

### December 17 Moonshot 02 RC2 Final (`63f3e5bc8`)

`cargo xtask verify` passed on macOS arm64 (`rustc 1.99.0`) at `63f3e5bc8283b8e5c60413a01ddf710440bf290f`, recording **4,598 passed, 0 failed, and 12 ignored across 228 suites**, `0` unsafe-ledger violations, `0` oxlint warnings/errors, `24/24` `compat-scoring.test.ts` (after merging RC2 evidence `04cd5f05b`), `9/9` `evidence/perf/preview-cpu/test_qualify.py`, and `5/5` `evidence/perf/moonshot02-qual` tests.

The packaged `moonshot02-rc2` Preview app (`Aux Engine Preview` sha256 `277dee8967a40c18f93057ed85730197a4ea6792170b7c62ad82344ff17b0ad3`, Mach-O UUID `89429F41-0460-357E-B686-1A1ADB37D226`) reached **all-time highs** on both 100-site suites: **74/100** `v3-strict` native journeys (`77/100` legacy, `74/89 = 83.1%` reachable, **16/20** priority, **5/5** historical probes PASS, `0` crashes, `0` timeouts; `+25` over Node B `49/100`) and **80/100** meaningful desktop, **68/100** recognizable desktop, **63/100** recognizable both widths, **48/100** Strong, and **10/20** priority Strong (`60/100` same-SHA overlap). Full summary, per-site priority breakdown, and deferred perf/soak/DMG gates are recorded in [docs/MOONSHOT-02-REPORT.md](MOONSHOT-02-REPORT.md), [native-journeys-100-moonshot02-rc2-run1-2026-12-17.json](../evidence/compat-lab/native-journeys-100-moonshot02-rc2-run1-2026-12-17.json), and [moonshot02-rc2-100-2026-12-17.json](../evidence/compat-lab/moonshot02-rc2-100-2026-12-17.json).

### December 17 Moonshot 02 Checkpoint 3 (`01526c8a0`)

`cargo xtask verify` passed on macOS arm64 (`rustc 1.99.0`) at `01526c8a0b333507be9c284a82be992d214b27e9`, recording **4,590 passed, 0 failed, and 12 ignored across 228 suites**, `0` unsafe-ledger violations, `0` oxlint warnings/errors, `22/22` `compat-scoring.test.ts` (`23/23` after merging Checkpoint 3 evidence `1c5f3829f`), `9/9` `evidence/perf/preview-cpu/test_qualify.py`, and `5/5` `evidence/perf/moonshot02-qual` tests.

The packaged `moonshot02-r3` Preview app (`Aux Engine Preview` sha256 `d589bef35f313af10938b713446f4a33af79f7a01cf6c3fd322b7b2b9ff090f6`, Mach-O UUID `97B43CE3-943B-3BBE-823D-BD2ACAB0FB9D`) achieved **all-time headless highs** (**80/100** meaningful desktop, **67/100** recognizable desktop, **60/100** recognizable at both widths, **47/100** Strong, **9/20** priority Strong including `developer-mozilla-org` `94.2` and `linear-app` `90.1`) and **68/100** `v3-strict` (`72/100` legacy, `68/91` reachable, `13/20` priority including `figma-com`, `github-com`, `notion-com`, `withaux-com`, `0` crashes, `0` hard timeouts). Reports: [native-journeys-100-moonshot02-r3-2026-12-16.json](../evidence/compat-lab/native-journeys-100-moonshot02-r3-2026-12-16.json) and [moonshot02-r3-100-2026-12-16.json](../evidence/compat-lab/moonshot02-r3-100-2026-12-16.json). Moonshot 02 targets (`>= 85/100` native, `>= 18/20` priority, `>= 85/100` both widths, `>= 16/20` priority Strong) remain open.

### December 16 Moonshot 02 Checkpoint 1 (`ecb2f496f`)

`cargo xtask verify` passed on macOS arm64 (`rustc 1.99.0`) at `ecb2f496f5eaa2733dcce825bb00b642a4790249`, recording **4,563 passed, 0 failed, and 12 ignored across 228 suites**, `0` unsafe-ledger violations, `0` oxlint warnings/errors, `20/20` `compat-scoring.test.ts`, `9/9` `evidence/perf/preview-cpu/test_qualify.py`, and `5/5` `evidence/perf/moonshot02-qual` tests.

The packaged `moonshot02-r1` Preview app built from that commit (`Aux Engine Preview` sha256 `8ffdb45e38852e7c604861bac3fc2091cf364d0a7df4eb1db5064fe1e81b1051`, Mach-O UUID `6148482A-5751-3A32-838A-E65C3C3013CE`) passed **71/100** stricter `v3-strict` native journeys (`71/92` reachable, `14/20` priority, `0` crashes, `3` timeouts), up from `49/100` on the Moonshot 02 Node B baseline (`eecc44525`). The headless 100-site run on the same commit recorded **79/100** meaningful desktop, **65/100** recognizable desktop, **57/100** recognizable at both widths, **46/100** Strong (`>= 80`), and **8/20** priority Strong, with engine timeouts down from `8` to `1`. Reports: [native-journeys-100-moonshot02-r1-2026-12-16.json](../evidence/compat-lab/native-journeys-100-moonshot02-r1-2026-12-16.json) and [moonshot02-r1-100-2026-12-16.json](../evidence/compat-lab/moonshot02-r1-100-2026-12-16.json). Moonshot 02 targets (`>= 85/100` native, `>= 18/20` priority, `>= 85/100` both widths, `>= 16/20` priority Strong) are not yet met.

### December 16 macOS Preview CPU Moonshot Qualification (`714cf8c91`)

`cargo xtask verify` passed on macOS arm64 (`rustc 1.99.0`) at `714cf8c91d2b994a34e4fe91362358938e259ccd`, recording **4,487 passed, 0 failed, and 12 ignored across 224 suites**, `0` unsafe-ledger violations across 55 crates, `0` oxlint warnings/errors across 42 files, `15/15` `compat-scoring.test.ts`, and `9/9` `evidence/perf/preview-cpu/test_qualify.py`.

Alternating `15s` warmup + `3 × 60s` packaged `Aux Engine Preview.app` qualification comparing Node B (`d234bc14e`) against Node Q (`714cf8c91`) on Apple Silicon macOS (`1120 × 760` pt, `2×` Retina, `AUX_CPU_TRACE_JSON` OFF during timed runs) reduced `https://withaux.com/` median tree CPU from **`74.75%` to `0.015%` (`-99.98%`)**, reduced the local trigger fixture from **`97.60%` to `7.21%` (`-92.61%`, `2,257` frames/75s)**, reduced minimized-window CPU from **`86.19%` to `0.016%` (`-99.98%`)**, held hidden-tab CPU at **`0.016%`** with `0` hidden paints, and completed a **10-minute (`606.49s`, `276`-cycle) nav/scroll/tab-switch soak** with `0` crashes (`329.84 MB` peak -> `305.64 MB` settled RSS). Full per-scenario tables, Mach-O UUIDs, diagnostic traces, and open gates (120 Hz hardware display) are recorded in [docs/CPU-MOONSHOT-REPORT.md](CPU-MOONSHOT-REPORT.md) and [evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json](../evidence/perf/preview-cpu/node-q-qualification-714cf8c91-2026-12-16.json).

### December 14 browser API and rendering update

`cargo xtask verify` passed on macOS arm64 with Rust 1.99.0.
The workspace run recorded **4,164 passed,
0 failed and 8 ignored across 218 suites**. The 32-frame animation test
built styles once. The CLI uses `--builtin-fonts` for pixel comparisons
and system fonts by default.

The headless loader now decodes gzip and deflate and preserves HTTP reason
phrases. Fetch checks redirects one hop at a time, including CORS preflights
and credential handling. Blob and ReadableStream bodies support reader
locking and byte consumption. The transport still buffers network bodies.
The FileReader smoke test covers construction and event dispatch only.
The virtual clipboard is local to a JavaScript realm and does not access
the operating system clipboard.

Rendering changes include CSS color serialization, stepped math, box
shadows, transition and animation events, and transformed geometry for
observers. JavaScript compilation now handles more literal returns,
floating-point arguments and Boolean properties.

The offline WPT runner produced the following results with the pinned
corpus on macOS arm64. Each row counts subtests. The runner serves static
files and substitutes origin components in `.sub` resources. Dynamic
server handlers and browser automation remain incomplete.

| Directory | Pass | Fail | Error | Unsupported | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| `css/css-color` | 12,395 | 71 | 3 | 0 | 12,469 |
| `dom/abort` | 35 | 0 | 0 | 2 | 37 |
| `dom/events` | 656 | 100 | 5 | 49 | 810 |
| `fetch/api/abort` | 64 | 17 | 1 | 15 | 97 |
| `fetch/api/headers` | 220 | 3 | 2 | 0 | 225 |
| `fetch/api/request` | 384 | 138 | 0 | 26 | 548 |
| `fetch/api/response` | 241 | 38 | 1 | 10 | 290 |
| `intersection-observer` | 125 | 186 | 3 | 23 | 337 |
| `resize-observer` | 44 | 34 | 4 | 2 | 84 |

Run `target/debug/wpt_dom_runner --tests .corpora/wpt/dom/events --corpus-root .corpora/wpt --out target/dom-events.json`
after building the workspace. Replace `dom/events` with any directory above.

### Earlier December 14 integration checks

`cargo xtask verify` passed on macOS arm64 with Rust 1.99.0. The
workspace recorded **4,151 passed,
0 failed and 8 ignored across 218 suites**, up from 4,139 passed with
8 ignored. The focused runs included 987 passes and 3 ignored tests in
the five rendering crates and 851 passes and 2 ignored tests across
`ae-js-vm`, `ae-runtime` and `ae-shell-headless`. Both counts include
documentation tests and overlap with the workspace run.

The DOM event run gained **52 passes** and retained every previously
passing subtest by file and name. With the same 189 files selected, 161
files produced subtests, up from 122. The additional results include
unsupported cases. Checkbox and radio pre-click activation and rollback
helped `Event-dispatch-click.html` improve from 10/33 to 30/33.

| DOM events | Pass | Fail | Error | Unsupported | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| Before | 427 | 290 | 12 | 38 | 767 |
| After | 479 | 237 | 5 | 89 | 810 |

Reproduce with `cargo run --release -p ae-testing --bin wpt_dom_runner -- --tests .corpora/wpt/dom/events --corpus-root .corpora/wpt --out target/wpt-dom-events.json`.
The corpus root makes shared support scripts available to the runner.

The [application tests](../crates/ae-runtime/tests/spa_frameworks.rs)
exercise hydration, batched events, two-way binding, history traversal,
JSON fetches, custom elements and layout observers. All five tests passed,
including an origin isolation check. These are self-contained patterns
modeled on React, Next.js, Vue and Svelte. Running production framework
bundles remains open.

At that checkpoint, the headless HTTP loader sent the request method, headers and body,
checked the document origin at every redirect and preserved HTTP error
responses. The transport ran synchronously behind a promise.

The [Chromium comparison](../tools/compat/README.md) uses `pnpm compat`
and Chrome for Testing 160.0.8195.7 at 800 × 600. All three classification
controls passed. The cart and gallery matched exactly. The article differed
at 74,467 pixels (maximum channel delta 238) and the dashboard at 1,070
(delta 71). The strict comparison exits 1 for those two pages. It runs
separately from `cargo xtask verify`.

The [development performance report](../evidence/perf-lab-report.json)
comes from `cargo build --release -p ae-renderer` followed by
`cargo xtask perf --enforce` on macOS arm64. These measurements describe
two local runs with uncontrolled background load. They cannot establish
a speedup or slowdown attributable to this patch.

| Measurement | Previous report | December 14 |
| --- | ---: | ---: |
| Local DOM workload, ops/s | 15,505 | 24,205 |
| Workload p50 / p99, ms | 286.20 / 509.24 | 190.11 / 256.36 |
| Cold start to first paint, ms | 9.78 | 14.74 |
| Renderer spawn, ms | 40.70 | 132.61 |
| Pre-warmed assignment, µs | 107.75 | 19.50 |

Both runs passed the startup and assignment budgets, synthetic memory
scaling and background throttling checks. The scheduler dropped zero
frames at 60, 120 and 240 Hz over 240 frames per rate. The RSS comparison
still requires measurements of both browsers on the same pinned host.

### Verification history

The runs below reflect the tools, hardware and corpus availability at the
time of each measurement. The summary above lists the latest run per host.

On 2026-12-14 at `b6b5d628b`, the macOS arm64 workspace run recorded
**4,139 passed, 0 failed and 8 ignored across 217 suites**. Ten new
regression tests cover live module exports across snapshots, arrow functions
that capture `this` before `super()`, Proxy traps and array operations
on sparse or very large array-like objects.

The integration also passed **13,774 of 13,774** targeted Tier 0 Test262
cases across the Proxy, Array prototype, class declaration and expression,
arrow, async arrow, `super`, module code, dynamic import and `import.meta`
directories. The [full corpus result](#full-test262-run) predates these changes.

On 2026-12-14 the working tree carrying the shell batch (Aux-style chrome
tokens, system fonts on user-facing surfaces, the idle tick with coalesced
scrolling and animation presentation) passed `cargo xtask verify` on macOS
arm64 with Rust 1.99.0: EXIT 0 in 9m31s under load, **4,122 passed, 0 failed
and 8 ignored across 217 test suites**, clippy `-D warnings` clean, cargo-deny
clean, oxlint 0/0, ledger 0 violations. Log sha256
`f843b22476ce8a53edace5ae9e77d4c908bc23e7419d1d077d61733b27cb8e43`. The extra
suite over the previous 216 is `system_fonts`, and the extra ignored test is
the manual `binary_window_presents_idle_animation_frames` WindowServer gate
(which passes when run with `--ignored` on macOS arm64).

On 2026-12-14 the live-site repair batch (size/margin grammars,
`text-align: justify`, unknown named grid lines, rotated/skewed text
outlines) passed `cargo xtask verify` on macOS arm64 with Rust 1.99.0:
EXIT 0 in 12m30s, **4,129 passed, 0 failed and 8 ignored across 217 test
suites**, clippy `-D warnings` clean, cargo-deny clean, oxlint 0/0, unsafe
ledger 0 violations, and no warning or failure marker in the log. The seven
new passes are the two justification geometry tests, the two implicit-grid
placement tests, the size-keyword grammar test, and the two rotated-text
paint tests. Log sha256
`beddd7555ead255ca251dc21c64173fd9ef95dfa02284bd8346567820e112006`.

On 2026-12-14 the native shell batch at commit
[`13a675861`](https://github.com/robzilla1738/aux-engine/commit/13a6758615defe2cd3b08dea7285d8a7ea4bf05f)
passed a cold native `cargo xtask verify` on Linux x86-64
(8 vCPU, 16 GiB, Ubuntu 24.04.4, kernel 7.0.0-44-generic,
rustc/cargo 1.99.0, cargo-deny 0.20.2, Node 22.24.0, pnpm 11.28.12): EXIT 0 in
433 s, **4,096 passed, 0 failed and 8 ignored across 217 suites**, every gate
green (fmt, build, clippy `-D warnings`, tests, specgen emit+check, four
corpus smokes, three parse audits, oracle pixel smoke, fuzz compile,
cargo-deny, unsafe ledger 0 violations, oxlint 0/0, WPT exclusions). The
verified bytes were `git archive` of the commit, not the worktree, and all
1,056 blob hashes matched `git ls-tree` (0 missing, 0 extra, 0 mismatched);
the C-locale manifest sha256 is
`89fdc80516173d065a34097d3bbdc4bdfc35c8100612e9a2b6889a40bd073987`. Log sha256
`3ce47e1cb9bebf46d41e967d7be48730f6ce4f7a0634599d593441309bbd457c`, identical
on the sandbox and locally. The macOS-to-Linux delta of −26 passed tests is
macOS-cfg-only test code (suite and ignored counts are identical). One
procedure deviation is recorded: at this commit `xtask` has no
`provision-corpora` subcommand, so the corpora were provisioned through the
documented `node tools/ci/provision-corpora.ts --workspace-tests` path (wpt
`791182be1d23`, html5lib `c5495c539ca8`, 0 failures). Linux arm64 native
verification remains open.

On 2026-12-14 [`12e3c9b9c`](https://github.com/robzilla1738/aux-engine/commit/12e3c9b9c447c0cc7dde96f4290fc3939c5e436a)
passed a native `cargo xtask verify` on Linux x86-64
(8 vCPU AMD EPYC, 15.6 GiB, Ubuntu 24.04.4, Linux 6.8.0-117,
rustc/cargo 1.99.0, cargo-deny 0.20.2, Node 22.24.0, pnpm 11.28.12): EXIT 0 in
638 s (10m38s), **4,092 passed, 0 failed and 7 ignored across 216 suites**,
every gate green (fmt, build, clippy `-D warnings` with zero warnings, tests,
specgen emit+check, four corpus smokes, three parse audits, oracle pixel
smoke, fuzz compile, cargo-deny, unsafe ledger 0 violations, oxlint 0/0, WPT
exclusions). The verified tree was `git archive HEAD`, not the live worktree:
`boat push` copied a tree that was being edited concurrently, so the runner
discarded that snapshot and pushed the archive; a sha256 manifest of 1,053
files matched the commit byte for byte (0 differing, 0 missing, 0 extra).
Corpora pins were `wpt 791182be1d23` and `html5lib c5495c539ca8` at the pinned
revisions. Log sha256
`f2f5d6117d29f650f5b7cbde7d48b1537930679b9584898b20700190edf4196d`. The
macOS-to-Linux delta of −26 passed tests is macOS-cfg-only test code (same
suite and ignored counts). Linux arm64 was unavailable for this run.

On 2026-12-14 the final tree of the same batch, after three more fatal-refusal
removals (outline-less glyphs paint blank, frames without bitmaps occupy their
UA box, `blur()` is a real layer filter, variable faces fall back to their
default instance with a counter), the paint-test corrections those forced, and
the rasterizer/pump follow-up (scanline edge filtering, sliding-window blur,
CLI animation-pump budget), passed `cargo xtask verify` on macOS arm64 with
Rust 1.99.0: EXIT 0 in 7m42s under concurrent load,
**4,118 passed, 0 failed and 7 ignored across 216 test suites**, clippy
`-D warnings` clean, cargo-deny clean, oxlint 0/0, ledger 0 violations. Log
sha256
`83db964e8288510608bf971f9a4c79eb8184fd408ada0c0f8683eddf09cd7c5f`. The four
reftest lanes on this tree remain css-color 313/321, css-display 224/226,
css-nesting 17/17, css-shadow 114/114 (668/678, 667 pixel-identical).

On 2026-12-14 the working tree carrying the render-time batch (Test262 GC
rooting, per-frame restyle removal, CSS animation timeline, bounded-parallel
subresource prefetch with typed deadlines, counted out-of-flow degradation,
generated `content` strings, subgrid auto-placement clamping, `img` dimension
hints, non-solid decorations, and modality-aware focus) passed
`cargo xtask verify` on macOS arm64 with Rust 1.99.0: EXIT 0,
**4,115 passed, 0 failed and 7 ignored across 216 test suites**, clippy
`-D warnings` clean, cargo-deny clean, oxlint 0/0, and the unsafe-ledger audit
at 0 violations with no new `unsafe` block. Log sha256
`8c21b8e49f9b2ace82cfd962ec184005ccd9fb74e168a935f8d5f42046d9e560`. The
four WPT reftest lanes measured on this tree are unchanged: css-color 313/321
(312 pixel-identical), css-display 224/226, css-nesting 17/17, css-shadow
114/114 (668/678, 667 identical).

On 2026-12-14 the working tree carrying the live-site breadth batch (JS inline
handlers, form submission, dynamic/defer scripts, PNG+JPEG+GIF+WebP decoding,
browser request headers, the image fallback projection, the timer GC fix, the
CSS value fixes, window chrome, and the scrollbar, on top of
[`65a0e3589`](https://github.com/robzilla1738/aux-engine/commit/65a0e3589f58dc38d088835e5d358276ef04c428))
passed `cargo xtask verify` on macOS arm64 with Rust 1.99.0: EXIT 0 in 3m57s
(307.83s user, 34.02s system), **4,080 passed, 0 failed and 7 ignored across
211 test suites**, real oxlint 0/0, cargo-deny clean with the new pure-Rust
image decoder dependencies (`jpeg-decoder` 0.3.2, `gif` 0.14.2,
`image-webp` 0.2.5) accepted by the unchanged license allowlist, and the
unsafe-ledger audit at 0 violations with no new `unsafe` block. Log sha256
`81b4d39a6c40a1e6a541c6d7fd732f4af9f7c604b69f67aac9d2a8b375747446`. The six
additional suites over the previous 205 are the new codec, dynamic-script,
live-input, chrome-render, and widget-control binaries.

On 2026-12-14 the working tree carrying this batch (live native-window input,
page-script execution, visual scroll, and widget form controls, on top of
[`9e3d85958`](https://github.com/robzilla1738/aux-engine/commit/9e3d859587e63da2347d7342803f23331561dfbd))
passed `cargo xtask verify` on macOS arm64 with Rust 1.99.0: EXIT 0 in 4m16s
(317.87s user, 46.74s system), **3,972 passed, 0 failed and 7 ignored across
207 test suites**, real oxlint 0/0, cargo-deny clean, and the unsafe-ledger
audit at 0 violations with every crate's budget unchanged (no new `unsafe`
block was added). Log sha256
`ebfd7f10d8644b64089110e847dbd3c0bd82e1cc1fcd5aaa3a89093e06ea5736`. The two
additional suites over the previous 205 are the new `ae-shell` live-input
integration binary and the new `ae-shell-headless` widget-control binary.

On 2026-12-14 [`9e3d85958`](https://github.com/robzilla1738/aux-engine/commit/9e3d859587e63da2347d7342803f23331561dfbd)
passed a cold native `cargo xtask verify` on Linux x86-64
(8 vCPU, 15 GiB, Ubuntu 24.04.4, Linux 7.0.0-44, rustc/cargo
1.99.0, cargo-deny 0.20.2, Node 22.24.0, pnpm 11.28.12): EXIT 0 in 575s
(9m35s), **3,933 passed, 0 failed and 7 ignored across 205 suites**, all
stages green including workspace clippy `-D warnings`, cargo-deny, the
unsafe-ledger audit (0 violations), oxlint (0 warnings, 0 errors), and the
WPT-exclusion check. 1,020 tracked files matched a `sha256` manifest of
`git archive HEAD` byte for byte. Log sha256
`e4ed0b95b40548cc2de7c3ffdd2bcd70a64c450cf3b49ba46fda71cc095f9b1c`. The
macOS-to-Linux delta of −22 passed tests is macOS-cfg-only test code, the
same inference the earlier Linux run recorded. This run covers Linux x86-64 for that revision only.

On 2026-12-13 [`249ad23b3`](https://github.com/robzilla1738/aux-engine/commit/249ad23b39852fca2f45b382f0903579667768b9)
— the merge head landing Tier 2 `Declare`+`InitName` pair lowering
(`14de89af1`) — passed `cargo xtask verify` on macOS arm64 with Rust 1.99.0:
3,914 passed, 0 failed and 7 ignored across 205 test suites, all gates green
including real oxlint in the main tree. The nine-directory Test262 slice is
again unchanged in counts (Tier 0 1,328/1,328; distinct native 877/1,328);
see the [regenerated traces](#javascript-call-optimization).

On 2026-12-13 [`02bbea1b3`](https://github.com/robzilla1738/aux-engine/commit/02bbea1b38e80ba73981f1737f17988853e0d1a9)
landed four slices on [`b3f61d57a`](https://github.com/robzilla1738/aux-engine/commit/b3f61d57a0a550df77f04dd677aee43355824bc8):
AppKit window input v2 (`a355a7ad7`), the inline atomic-drop fix
(`18c891f00`), opacity `transitionend` (`1ac491eac`), and two-stop
linear-gradient backgrounds (`3b6631dbb`). The `ae-appkit` `EventCounts::record`
gate in this status commit keeps that method for the macOS arm64 pump and for
tests, so a Linux `x86_64-unknown-linux-gnu` clippy build does not warn on a
dead method (cross-target clippy `-D warnings` reconfirmed clean on macOS arm64).
`cargo xtask verify` on that tree, macOS arm64, Rust 1.99.0, exited 0 in 292s:
3,955 passed, 0 failed, 7 ignored across 205 suites, real oxlint 0/0, ledger
scanner `ae-appkit` 29/29 (log sha256
`17530154ffebceb7594b4ce8373448f24ed322ad9aef60af0bcac204a20ab264`). The
css-color reftest receipt regenerated with this commit is 313/321 (312
pixel-identical). See [Measured rendering](#measured-rendering). The Linux x86-64
run at `9e3d85958` above covers the subsequent Clippy fix. Linux arm64 native verification, full-corpus denominators
beyond the measured slices, and the pinned-performance lab remain open.

On 2026-12-14 [`3720a1664`](https://github.com/robzilla1738/aux-engine/commit/3720a16640acaf140db365e7ba79433f25f8ecc0)
— identical code to [`51665178f`], plus STATUS/Test262-evidence regeneration
— passed a cold native `cargo xtask verify` (EXIT 0, 868s) on Linux x86_64 in
a sandbox (8 vCPU, 15 GiB, Ubuntu 24.04.4,
`x86_64-unknown-linux-gnu`, rustc/cargo 1.99.0, cargo-deny 0.20.2; log sha256
`1f62bb34111090b68c6e141bcd647590d554a3d9aa4b3c14bd4b834b4619ed49`). All 13 stages passed, including workspace
clippy `-D warnings` (the `ae-sandbox`, `ae-text`/`ae-raster`, `ae-shell`, and
appkit-lint fixes above are what make this stage pass on Linux; pristine
`92ad537` failed it on the `ae-sandbox` lint) and real oxlint (0 warnings,
0 errors). Linux tests: 3,875 passed, 0 failed, 7 ignored across 205 suites,
versus 3,897 on macOS at the same code — the −22 delta is inferred to be
macOS-cfg-only tests not compiled on Linux (marked inference; suite and
ignored counts are identical). The N00 smokes pass natively on Linux,
including `renderer_is_fully_namespaced_with_strict_seccomp`,
`exchanges_typed_messages_over_socket_pair`,
`socket_ipc_session_isolates_sites_and_restarts_crashed_child` (warm-spare
reuse and crash restart),
`canonical_interaction_replays_identically_across_macos_wayland_and_headless`,
and `window_refuses_honestly_off_macos`. Honest gaps: Linux arm64 native
verification remains open. The upstream parse-audit corpus rows
were skipped (AUX_* corpus env unset; the Test262 corpus is unprovisioned in
the sandbox), so those rows are open, not passed; pinned-performance-lab,
72-hour fuzz, and energy runs remain open as listed below. Reproduced from
scratch on a second fresh VM (corpora,
toolchain, and dependencies all provisioned by the run) at `41403f97`: cold
verify EXIT 0 in 507s with identical 3,875 passed / 0 failed / 7 ignored
counts across 205 suites (log sha256
`fbcc699030d696e716c26af80389fe1a66799f8e07fd376b11ad7e335c9db1d6`).

On 2026-12-13 [`51665178f`](https://github.com/robzilla1738/aux-engine/commit/51665178f1f90d87727159aeb98dc0861678421a)
— the merge head landing Tier 2 `GetName` lowering (`dd1295cc4`) and the
`ae-shell` off-macOS test lint fix (`9055e036`, a test-only whole-`Result`
assertion preserving the exact refusal-message check; it was the sole Linux
clippy failure at the parent revision) — passed `cargo xtask verify` on
macOS arm64 with Rust 1.99.0: 3,897 passed, 0 failed and 7 ignored across
205 test suites, all gates green including real oxlint in the main tree. The
nine-directory Test262 slice is unchanged in counts (Tier 0 1,328/1,328;
distinct native 877/1,328) and the css-color lane is unchanged at 312/321.
Linux x86_64 full native verification rerun on this revision passed on
2026-12-14 (see the paragraph above). (At the parent revision the sandbox
run proved every Linux stage green except that one lint, supplementally.)

On 2026-12-13 [`15276d3ad`](https://github.com/robzilla1738/aux-engine/commit/15276d3addc3f02f89b592da45e93d7ab8a717bd)
— the merge head landing the Linux clippy fixes (`8e85becb` ae-text/ae-raster,
`5930127c` ae-shell), the ae-jit/ae-testing x86_64 test-cfg fixes (`6a01eb1a`),
and the native AppKit window slice (`27335dc25`) — passed `cargo xtask verify`
on macOS arm64 with Rust 1.99.0: 3,885 passed, 0 failed and 7 ignored across
205 test suites, with the dependency, unsafe-ledger/anti-slop, and oxlint
gates green in the main tree. The workspace now has 54 crates; the new Tier 1
`ae-appkit` crate carries its own unsafe-ledger entry (25/25 blocks) with
every pre-existing budget unchanged. The css-color reftest lane is unchanged
at 312/321. Linux x86_64 full verification on this revision is pending a
native sandbox rerun and is not claimed here.

On 2026-12-13 [`da6cbbf47`](https://github.com/robzilla1738/aux-engine/commit/da6cbbf47d1a04a0dbb78f481a68f13c2daeab62)
— the merge head landing opacity computed-value clamping (`551a6c5b`), legacy
sRGB resolve quantization (`032350841`), Tier 2 `LoadUndef` lowering
(`475756ff`), and the `ae-sandbox` Linux clippy fix (`cb6f163`) — passed
`cargo xtask verify` on macOS arm64 with Rust 1.99.0. The workspace reported
3,880 passed, 0 failed and 6 ignored across 203 test suites; the dependency,
unsafe-ledger/anti-slop, and oxlint gates all ran green in the main tree. The
recursive rendering lanes now measure 667/678 pairs (666 pixel-identical):
css-color rises to 312/321 with the opacity-clamping row and the three legacy
HSL rows passing at zero tolerance. The nine-directory Test262 slice keeps
Tier 0 at 1,328/1,328 and raises distinct native execution to 877/1,328.
Linux x86-64 verification of this revision is tracked separately and is not
claimed here.

On 2026-12-13 [`475846544`](https://github.com/robzilla1738/aux-engine/commit/475846544a1fb3718504e03232e06906aff25b7f) passed `cargo xtask verify` on macOS
arm64 with Rust 1.99.0. The workspace reported 3,864 passed, 0 failed across 203
test suites. Dependency and unsafe-code audits passed.
The recursive rendering lanes measure 663/678 pairs with every case of the
former 482-pair baselines still passing and byte-identical artifact hashes on
repeated runs. The `display` animation lanes pass 67/67 subtests; the recursive
`testharness.js` scans measure css-display 712/714, css-nesting 126/126 and
css-shadow 403/409; the top-level lanes measure 645/650.

On 2026-12-12 [`2a568cc7f`](https://github.com/robzilla1738/aux-engine/commit/2a568cc7f9d36b9413409202a754fd8c18dfc343) passed `cargo xtask verify` on macOS
arm64 with Rust 1.99.0. The workspace reported 3,812 passed (including
eight documentation tests), 0 failed and 6 ignored. Dependency and
unsafe-code audits passed. The ignored tests include a known specificity
issue where relative selectors gain `:scope` specificity, a 32 GiB sweep, two timing
runs, golden image regeneration and a documentation example.
The headless CLI tests now check successful `min-content` rendering and
reject a canvas wider than the device limit without writing a partial PNG.
The headless IPC replay completed eight steps. All 13 saved rendering and
Test262 reports passed the per-case regression checks against `6de4db404`.
The roadmap consistency check and its 12 tests passed.

On 2026-12-11 separate checks passed for the evidence tools (104 tests), offline
provisioning (3) and the roadmap (12).
The headless block render matched its golden PNG byte for byte.
A JavaScript smoke case agreed with both V8 and JavaScriptCore.
The codegen and publication layers target all three primary platforms.
[`ae-codegen`](../crates/ae-codegen/src/lib.rs) implements strict W^X page
publication across macOS `arm64` (`MAP_JIT` + `pthread_jit_write_protect_np` +
`__clear_cache`), Linux `arm64` (`PROT_READ | PROT_WRITE` -> `mprotect(PROT_READ | PROT_EXEC)` +
`__clear_cache`), and Linux `x86-64` (`PROT_READ | PROT_WRITE` -> `mprotect(PROT_READ | PROT_EXEC)`)
without increasing the 9-block unsafe ledger, alongside an `x86-64`
ISLE instruction selector, System V AMD64 calling convention (`rdi, rsi, rdx,
rcx, r8, r9` + caller stack `[rsp + frame + 8/16]` -> `rax`), 16-byte aligned
`rsp` spill frames, constant blinding, Spectre `lfence` masking, SSE2/SSE4.1
float emission, and safe `x86-64` byte-stream emulation (47/47 `ae-codegen`
tests passing across `Arm64` emulation, `X86_64` emulation, and host W^X
execution). [`ae-wasm`](../crates/ae-wasm/src/jit.rs) reuses the shared
`ae-codegen` backend (`0` added `unsafe` blocks) for straight-line numeric
functions and mid-loop OSR (`PublishedLeaves`), attaching `PeakStats` and
`SmtProof` results while recording native W^X execution strictly separately
from `Arm64`/`X86_64` emulation, NaN/truncation guard exits, and bytecode
interpretation (171/171 `ae-wasm` tests passing).

The workspace gate also passed on `74b25054c`, `7f92181425`, `d918d4b967`, `455c293c29`, `819bf2e46d`,
`ffceabc403`, `8bb6f19df6`, and `6a43654316`.

## Node states

Only **N00** is `accepted`. **N01** is `active`. **N02–N20** are `verified`
checkpoints, not accepted. **N21** is `planned` and waits on N20.

The [N20 evidence](../proofs/README.md) records 4 GC and 13 URL model
checks verified by Verus. These are separate models with Rust conformance
tests. The saved runs also cover three URL model tests under Miri and one
SMT rule family. The instrumented GC latency test failed its timing budget.
None of these historical runs certifies the current engine.

Kani, Lean, CHERI, full SMT coverage, PGO, BOLT, energy measurement, pinned
performance runs, Linux daily use, a 72-hour fuzz run, and an external review
remain open. Do not begin N21 certification or use the 2026-12-09 matrix as
evidence for this revision.

## Measured rendering

The [runner](../crates/ae-testing/src/bin/wpt_reftest_runner.rs) scans each
suite recursively for `.html`, `.xht`, `.xhtml` and `.xml` documents with one
positive reference or a matching sibling reference. Mismatch comparisons are
reported as explicit skips. Multiple positive references are reported as
skips. On 2026-12-13 discovery expanded from top-level files only to the
full nested tree, adding XHTML documents and their streaming script execution;
the evidence receipts below are the recursive measurements. Every case of the
former top-level baselines (267 `css-color`, 91 `css-display`, 17 `css-nesting`,
107 `css-shadow`, 482 in total) still passes inside the recursive lanes with
zero regressions.

The [WPT results](../evidence/reftests/) use an 800×600 viewport
and zero command-line tolerance. The runner honors each pair's WPT fuzzy
metadata. The [CI check](../tools/evidence/reftest_ratchet.py) compares
individual cases and rejects missing results, wider tolerances, and
increases in measured differences even inside an allowed range.

| Suite | Passed | Pixel-identical | Failed / errors / skipped |
| --- | ---: | ---: | ---: |
| [CSS Color](../evidence/reftests/css-color.json) | 320/321 | 320 | 0 / 0 / 1 |
| [CSS Display](../evidence/reftests/css-display.json) | 226/226 | 226 | 0 / 0 / 0 |
| [CSS Nesting](../evidence/reftests/css-nesting.json) | 17/17 | 17 | 0 / 0 / 0 |
| [CSS Shadow](../evidence/reftests/css-shadow.json) | 114/114 | 114 | 0 / 0 / 0 |

The December 14 run improved from 668 to 672 passes across 678 pairs.
Pixel-identical pairs rose from 667 to 671. Errors dropped from one to zero.
Inline opacity groups and stacking order fixed `t32-opacity-zorder-c.xht`
and both `t32-opacity-offscreen-multiple-boxes` cases. Grayscale compositing
fixed `animation/opacity-animation-ending-correctly-002.html`.

The later shadow update made `animation/contrast-color-interpolation.html`
pixel-identical, bringing the total to **673 passes and 672 exact matches**.

December 17: the two `css-color` pairs and both `css-display` run-in pairs are
closed, so the recursive total is now **677 passes, 676 exact, one skip and zero
failures** of 678 pairs. `css-color` is 320/321 (the one skip is a `rel=mismatch`
pair) and `css-display` 226/226. The `css-shadow` subtest surface also grew from
223 to 407 subtests with all 407 passing
([`css-shadow` closure](../../evidence/moonshot03/css-shadow-closure.md)).

The two `css-color` pairs were closed by snapping axis-aligned box edges to the
device pixel grid (`Rect::pixel_snap`, CSS Backgrounds 3 §2.4, CSS 2.2
§17.5.1): a translucent colour then paints exactly like its pre-composited
opaque equivalent, which is what the references encode. Vector paths, rounded
corners and clips keep analytic antialiasing. The `inline` render golden was
regenerated because decoration lines are hard-edged now. Both pairs pass at
channel threshold 0 and pixel budget 0 with byte-identical artifacts.

- The runner skips `css-color/t31-color-text-a.xht` because it requires a
  mismatch comparison.
- `css-display`: `run-in/run-in-float-between-002.xht` and
  `run-in/run-in-replaced-001.xht` now match their references
  pixel-identically; see the note below.
- `css-color`: the odd fractional rows in `t422-rgba-values-meaning-b.xht`
  and `t425-hsla-values-b.xht` now match exactly, because box edges snap
  instead of being antialiased; no tolerance was widened (threshold and pixel
  budget stay 0).
- Finding carried forward, not yet fixed: a `<style>` inside an XHTML document
  keeps its `<![CDATA[` markers, so the whole sheet is dropped rather than only
  the wrapped rule. Both sides of every affected pair lose it identically, which
  is why the pairs still match; `t31-color-text-a.xht` needs it fixed before
  `rel=mismatch` support would be useful.

The previously blank `css-shadow` comparison for `part/exportparts-layered.html`
now paints 13,728 non-background pixels on each side with zero differences.
Root-relative font sizing and nested shadow-part forwarding both affect this case.

Both `css-display` run-in pairs pass at threshold 0 and pixel budget 0. A float
that a run-in sequence jumps over is now carried past the block the run-in
joins, so it can no longer shorten the line the run-in starts: the run-in
generates that line's first box, so the float no longer precedes it, and CSS
2.1 §9.5.1's rule that a float's outer top may not be higher than a line box an
earlier element generated leaves it at the block's trailing edge. The replaced
run-in already resolved its percentages against the target's content box, so
`run-in-replaced-001.xht` also needed its pinned reference to carry the target's
leading "Start of block." text, which the reference omitted while the test kept
it. Re-measured with the same runner: `css-display` 226/226, `css-nesting`
17/17, `css-shadow` 114/114, `css-color` 320/321 with the one documented skip.

The [DOM runner](../crates/ae-testing/src/bin/wpt_dom_runner.rs) uses
`--top-level-only --testharness-only --corpus-root .corpora/wpt` for the
following CSS results. The December 17 run records **834/834 subtests**
(246 colour + 55 display + 126 nesting + 407 shadow) with no failures, errors
or unsupported rows. The former `slotted-text-with-flex.html` declarative
shadow-root error is fixed: the file now passes as a reftest at threshold 0.

| Suite (`testharness.js`) | Files | Passed | Failed / errors / unsupported |
| --- | ---: | ---: | ---: |
| [CSS Color](../evidence/wpt-css-testharness-css-color.json) | 22 | 246/246 | 0 / 0 / 0 |
| [CSS Display](../evidence/wpt-css-testharness-css-display.json) | 24 | 55/55 | 0 / 0 / 0 |
| [CSS Nesting](../evidence/wpt-css-testharness-css-nesting.json) | 24 | 126/126 | 0 / 0 / 0 |
| [CSS Shadow](../evidence/wpt-css-testharness-css-shadow.json) | 100 | 407/407 | 0 / 0 / 0 |

The four tentative CSS Shadow `has-slotted-functional-changing` cases now pass,
as does the previously unsupported `:hover` row, and the denominator grew from
222 to 407 subtests with nothing lost. The runner now serves
static corpus files through the engine's Fetch API, including the interface
definitions used by `idlharness.html`.

Recursive `testharness.js` measurement (nested directories included, first
full scan on 2026-12-13): `css-display` passes **712/714** subtests across 47
files — the two failures are the `<dc-listbox>` custom-element rows of
`accessibility/display-contents-widget-container-roles.html`, which need
`ElementInternals` role/label reflection — and the `animations/` lane
(`display-interpolation.html` + `display-interpolation-none.html`) passes
**67/67** covering Web Animations, CSS Animations, and CSS Transitions rows
of discrete `display` interpolation. `css-nesting` passes **126/126** and
`css-shadow` passes **403/409** recursively (the same four upstream tentative
`has-slotted` rows). The recursive `css-color` scan reaches 74 files and
12,469 subtests with 8,790 passing (up from 8,733 before opacity
computed-value clamping; the HSL resolve quantization does not change this
lane); the bulk failures remain the nested serialization, `color-mix()`,
relative-color, and animation rows already tracked as reduction targets.

The four reftest lanes and both `testharness.js` lanes were re-measured on
2026-12-14 against the tree that became
[`65a0e3589`](https://github.com/robzilla1738/aux-engine/commit/65a0e3589f58dc38d088835e5d358276ef04c428)
(the widget-control, live-scroll, and click-dispatch batch) with
`--corpus-root .corpora/wpt` at pin `791182be1d23`:
**css-color 313/321 (312 pixel-identical), css-display 224/226, css-nesting
17/17, css-shadow 114/114 — 668/678 pairs, 667 identical — and zero cases
changed status against `evidence/reftests/*.json`.** The top-level
`testharness.js` lanes measured 645/650 (css-color 246/246, css-display 55/55,
css-nesting 126/126, css-shadow 218/223) with an empty row-level diff against
the receipts; the recursive lanes measured css-color 8,790/12,469,
css-display 712/714, css-nesting 126/126, and css-shadow 403/409. That run also
corrected two documentation denominators: the top-level lane is 650 subtests,
not 648 (the receipts' own rows sum to 650), and the recursive `css-shadow`
denominator is 409, not 407. The second recursive error is
`part/interaction-with-nested-pseudo-class.html`, which calls the WPT
`test_driver.bless()` helper this harness prelude never implemented; it is a
harness API gap, not a rendering change. Seven `css-display` pairs keep
matching at zero delta while both sides' paint changed (the widget/form-control
batch adds visible control boxes to `display-contents-*-inline-flex-001`,
`display-table-cell-on-button`, and the `part`/`slotted` placeholder cases);
`css-color` and `css-nesting` receipts are byte-identical.

Every passing pair outside the one documented vacuous case has visible non-blank
content, including all 482 formerly top-level baseline cases. `display-contents-details-001.html`
now synthesizes the default `"Details"` summary legend when a `<details>` element has no
direct `<summary>` child (498 non-background pixels per side, verified against an independent
summary control in `replaced_elements.rs`). Three formerly blank SVG text pairs have
2,400, 6,000 and 1,600 non-background pixels per side.

In `css-display` all 224 passing pairs match pixel-identically, including all 22 `display-contents-dynamic-`
pairs, `::first-letter` inheritance across inline and `display: contents` ancestors, collapsed
top-margin BFC float offsets under `::first-line`, `<select>`/`<optgroup>`/`<option>` layout,
and nested `<iframe>`/`<object>` browsing contexts (`contentDocument`/`contentWindow`, isolated
child script execution, non-reloading `onload` dispatch across CSS `display` changes, and
child viewport rasterization). All rendered sides across the four suites reported zero script
errors and zero unsupported SVG elements.

`clip-opacity-out-of-flow.html` differs by one channel step on 50,000 pixels.
Its upstream metadata allows one step on up to 60,000 pixels. The five
`host-nesting` cases that previously stopped at `shadow-root` now pass.
The runner measures non-background pixels, script errors, executed
scripts and unsupported SVG elements on each side. CI also rejects
a visible pass becoming blank on both sides. The [canvas tests](../crates/ae-shell-headless/tests/canvas_background.rs)
check expected colors directly, including empty pages, translucent
backgrounds and containment. The canvas uses the root background or,
when the HTML root has no image and its color is transparent, the first
eligible body background. The source box does not paint it twice.
The CPU rasterizer [samples repeating images](../crates/ae-raster/src/cpu.rs)
across partial tiles in one command. The [PNG decoder](../crates/ae-codec/src/png.rs)
handles non-interlaced 1-, 2-, 4- and 8-bit indexed images with palette
transparency. GPU image commands remain unsupported.

[Container queries](../crates/ae-style/src/container.rs) select the nearest
eligible ancestor in the flattened tree. Container names preserve case.
Style queries compare computed colors and alpha for single `<color>`
registrations. Unregistered custom properties compare substituted tokens.
The `contrast-color-style-query` and `host-in-document-descendant`
pairs previously matched with empty white images. Both now render
480,000 opaque green pixels per side. The `display-contents-root-background`
pair matches the solid-color reference using a repeating indexed PNG.

The earlier [render report](../evidence/render/RESULTS.md) preserves its
original measurements.

Open and closed shadow roots have separate style scopes. Host rules
participate in the cascade, including the reversed priority for important
declarations. The flattened tree projects named slots and fallback content.
Document hit testing retargets shadow descendants to the host.
Text inherits through boxless slots and `display: contents` ancestors.
The [text tests](../crates/ae-shell-headless/tests/contents_text.rs) cover
assigned, fallback, and adjacent text runs.
[Render tests](../crates/ae-shell-headless/tests/shadow_render.rs) cover
nested scopes, pseudo-elements, and slot assignment.

Nested slot assignment preserves the contributing scopes for `::slotted()`
and the inherited style for text. The checks include the tentative
functional `:has-slotted()` cases. The [selector suite](../crates/ae-style/tests/selectors_wpt.rs)
passes 310 parsing cases including heading and class prefix selectors.
Heading matching covers native HTML heading levels. Quirks mode folds
ASCII case for IDs and ordinary classes. Class prefixes stay case-sensitive.
It also passes 125 static matching checks. The [live DOM test](../crates/ae-testing/tests/selectors_live.rs)
executes the fixture scripts for another 12 assertions on detached trees.

- Template contents are accessible through a stable `DocumentFragment`.
  Cloning it into a closed shadow root leaves the source inert.
- [Stylesheet tests](../crates/ae-shell-headless/tests/shadow_stylesheets.rs)
  cover scoped sheet disabling and slot reassignment.
  [Import tests](../crates/ae-runtime/src/dom/stylesheets/imports.rs)
  cover nested imports relative to the parent sheet. Cycles, unsupported layer and `supports()`
  conditions, and resource limits produce explicit import failures.
- [Form control tests](../crates/ae-shell-headless/tests/control_render.rs)
  check live text values, placeholder visibility, and distinct paint for
  `::placeholder` and `::file-selector-button`. Password display uses
  masked text. File controls render the empty selection state. A native
  file picker remains open.
- [Widget control tests](../crates/ae-shell-headless/tests/widget_controls.rs)
  (2026-12-14): every `input` type now projects a box instead of refusing the
  whole page. Before this change `<input type=checkbox>` (or radio, submit,
  button, color, range, image, date, …) made the renderer fail with
  `unsupported layout input element: input`; only text-like types rendered.
  Layout gives widgets the desktop UA sizes (`13x13` checkbox/radio,
  `44x23` color, `129x21` range, `16x16` opaque) as border-box boxes
  (WHATWG HTML §15.5.1, CSS UI 4 §3.1); buttons paint their `value` or the
  UA `Submit`/`Reset` label; date and time fields show their UA pattern
  (`mm/dd/yyyy`, `--:--`, …). A renderer pass writes the UA widget state into
  the computed style: a checked checkbox or radio fills, a color input paints
  its simple-color value, and a range paints its track. Limits: the checkbox
  has no check glyph (checked is a solid fill), the radio has no dot, the
  range has no thumb, `select` popups and a native file picker do not open,
  and author `background-color` on those four widget types is overridden by
  the UA presentation.
- [Inline SVG tests](../crates/ae-shell-headless/tests/svg_scopes.rs)
  cover rectangle fills and user-space rectangular clips with local ID lookup. A matching
  ID in a different shadow tree cannot supply the clip. Clipping in
  object bounding box coordinates and general paths remain incomplete. Unsupported transforms are reported on the affected
  element. Negative rectangle coordinates and viewport clipping preserve
  the original rounded corners.

[SVG text tests](../crates/ae-shell-headless/tests/svg_text.rs) check
positioned horizontal text, inherited fills, baseline shifts, hidden and
boxless spans, uniform viewBox scaling and local text references. The
checks compare every pixel against expected glyph bounds and paint order.
Nonuniform scaling, text transforms and filters, general `use` references
and text paths remain open.

[Replaced element tests](../crates/ae-shell-headless/tests/replaced_elements.rs)
cover single-image CSS replacement, including dynamic `content: url()`,
widget sizing, fallback suppression under `display: contents`, default `<details>`
summary control synthesis, and nested `<iframe>`/`<object>` browsing-context persistence
across CSS `display` toggles. Paint looks up images and child frame bitmaps by DOM slot
even when fragment order differs. The three CSS Color tagged and untagged image pairs
each paint the expected 40,000 green pixels. Cross-origin out-of-process frames in the
headed shell, missing-image alternative text, multi-item replacement and platform button
themes remain open.

[Table spacing tests](../crates/ae-shell-headless/tests/table_spacing.rs)
distinguish the zero CSS initial value from the HTML table rule of 2px.
Anonymous tables inherit the parent spacing. The rendering loop resolves
[`document.fonts.ready`](../crates/ae-js-vm/src/exec/dom_fonts.rs) after
the document view finishes font selection and layout. The [runtime test](../crates/ae-runtime/tests/document_fonts.rs)
checks promise identity and callback order. The [paint test](../crates/ae-shell-headless/tests/font_ready.rs)
checks both successful and failed font loads. This covers initial readiness
for stylesheet fonts. Dynamic `FontFace` registration, load cycles and the
rest of the `FontFaceSet` API remain open.

[SVG effect tests](../crates/ae-shell-headless/tests/svg_effects.rs)
compare individual channels with independent expectations for linear
gradients, flood colors and diffuse lighting. The six rectangles in
`color-svg-visited.html` previously painted black on both sides. The
2026-12-13 receipt is still pixel-identical and now records 15,100
non-background pixels per side (was 7,500). The
new tests check the two link colors independently and exercise clipping,
tree-scoped references and lighting interpolation. The current path covers
rectangle fills and single-stage flood or point-light diffuse filters.
Radial gradients, gradient transforms, referenced gradients and multi-stage
filter graphs remain open.

The [marker tests](../crates/ae-shell-headless/tests/marker_text.rs) compare
outside text markers to independently positioned glyphs. They cover ordered
list starts, reversed order, explicit item values, and scoped custom counters
in paused keyframes. Two CSS Shadow comparisons originally agreed because
neither side drew a marker. The controls check distinct ink on either side
of the discrete animation boundary. [Counter formatting](../crates/ae-style/src/marker_counter.rs)
supports cyclic, fixed, symbolic, numeric, alphabetic, additive and extends
systems with text symbols. Image symbols and some complex predefined
numbering systems remain open.

`font-kerning` and `font-feature-settings` affect [text shaping](../crates/ae-text/src/shape.rs),
including intrinsic measurements, inline layout and math. Feature tags
preserve case. Explicit feature settings can override the kerning default.

The [boxless text and sizing tests](../crates/ae-shell-headless/tests/contents_text.rs)
cover generated content, inherited color and inline flex sizing. Anonymous
table boxes wrap misparented content in projected order. A fieldset
selects its first in-flow legend after slot and contents projection.
[Geometry and pixel tests](../crates/ae-shell-headless/tests/cssom_view.rs)
check the legend gap and the order of the remaining content.

Inline-block percentage heights use the containing block's definite
height. Whitespace between flex or grid items no longer creates empty
items. The [geometry tests](../crates/ae-layout/tests/geometry.rs) cover
both behaviors.

The [CSS Shadow host subset](../evidence/render/css-shadow-host.json)
(`css/css-shadow` with `--filter host-`) passed 38/38 at zero tolerance.
The [built-in fonts](../crates/ae-text/src/builtin.rs) derive printable
ASCII glyphs from the same 5×8 bitmaps. Both include a U+2022 password
bullet. The default Aux Sans uses proportional advances. Explicit
monospace text keeps the fixed-width Aux Mono metrics. Layout and painting
use the same family selection. See the [fixture guide](../crates/ae-shell-headless/tests/pages/README.md)
for the resulting line breaks and image sizes.

## JavaScript call optimization

The [call planner](../crates/ae-jit/src/inline.rs) can inline numeric leaves
with own integer property reads in arguments and function bodies. It checks
the target identity and property assumptions before using the compiled
region. Changed bindings and getters have [replay tests](../crates/ae-jit/tests/inline.rs).
The VM uses the callee realm's intrinsic array iterator for `arguments`.

Tier 2 preserves Boolean results through comparisons, branches, calls,
property stores, and deoptimization. The [numeric differential test](../crates/ae-jit/tests/tier2_integer.rs)
covered 22,140 cases with 15,951 native executions, 6,189 guard bailouts
and zero differences from the interpreter. These include 1,021 native
remainders. When both inputs fit signed 32-bit integers, the compiler
truncates the quotient to 64 bits and computes the residual in integer
registers. Negative dividends retain the sign of a zero result. A zero
divisor produces NaN. The [floating-point comparison](../crates/ae-jit/tests/f64_differential.rs)
covered 13,434 cases with 11,348 native executions, 2,086 deoptimizations
and zero differences.

[Tier 1 and Tier 3 loops](../crates/ae-jit/src/loop_osr.rs) publish their
numeric outputs together once and reuse the executable mapping. The inner
loop can run natively while its enclosing loop stays interpreted. Tier 3
applies the peak optimizer to every output. Its constant folds cover some
remainders whose division expansion would give the wrong result. Loops with unbounded
binary64 remainders still require the interpreter. The entry guards avoid calling
proxy traps before a bailout.

The [Test262 adapter](../crates/ae-testing/src/test262_vm.rs) requires
native execution in each required strictness variant. It excludes emulation
and loops in previously linked harness functions. A native helper followed
by an expected JavaScript exception retains its execution evidence.

[Return-path tests](../crates/ae-jit/tests/peak_return.rs) exercise guarded
arithmetic and strict equality on values already computed by the VM.
Tier 1 can compile a short return expression. Tier 3 checks that the result
reaches the function's own return, including across branches. A discarded
operation cannot qualify as a returned value. Numeric comparisons account
for NaN and signed zero. String equality compares UTF-16
code units until a mismatch or the end.
The engine reuses the executable mapping across repeated calls.
Tiers 1 and 3 compare objects by their current heap identities and compare
symbols, Booleans, null and undefined by their tagged values. Tests cover
moving collection, proxies and throwing callbacks. BigInt equality falls
back to the interpreter because different table entries can hold equal values.

The [Test262 check](../tools/evidence/test262_ratchet.py) compares each
case by tier on macOS arm64. All 1,328 cases across nine directories at
revision `380d42b73e4b` passed in the interpreter. There were no harness
errors. Each compiler column counts cases with verified native execution
in every required variant. See the [reproduction guide](EVIDENCE-BUNDLE.md#check-native-test262-execution).

| Directory | Tier 0 | Tier 1 | Tier 2 | Tier 3 | Divergent cases |
| --- | ---: | ---: | ---: | ---: | ---: |
| [arguments-object](../evidence/test262-arguments-all.json) | 263/263 | 1 | 192 | 178 | 13 |
| [statements/while](../evidence/test262-while-all.json) | 38/38 | 0 | 19 | 1 | 18 |
| [expressions/less-than](../evidence/test262-less-than-all.json) | 45/45 | 0 | 38 | 1 | 42 |
| [expressions/modulus](../evidence/test262-modulus-all.json) | 40/40 | 0 | 35 | 3 | 33 |
| [Array.prototype.map](../evidence/test262-array-map-all.json) | 216/216 | 97 | 179 | 159 | 6 |
| [Array.from](../evidence/test262-array-from-all.json) | 47/47 | 3 | 30 | 17 | 19 |
| [Array.prototype.every](../evidence/test262-array-every-all.json) | 218/218 | 109 | 171 | 164 | 18 |
| [Array.prototype.some](../evidence/test262-array-some-all.json) | 219/219 | 105 | 171 | 166 | 15 |
| [Array.prototype.filter](../evidence/test262-array-filter-all.json) | 242/242 | 62 | 215 | 174 | 15 |
| **Total** | **1,328/1,328** | **377** | **1,050** | **863** | **179** |

The three native columns overlap. Of the 1,328 cases, 377 ran native code
in all three tiers, 486 in Tiers 2 and 3 only, and 187 in Tier 2 only.
That gives **1,050 distinct cases with native execution** and 278 without.
The largest increase was in Array.prototype.filter, where Tier 2 went
from 130 to 215 cases. All nine directories retained every previously
recorded native pass in each tier.

#### Earlier compiler measurements

At the 877-case checkpoint, Tier 2 `LoadUndef` lowering — undefined provenance admitted only for
equality consumption, with arithmetic, relational, unary, truthiness, and
selection on undefined remaining typed refusals — accounts for the gain
from the previous 745. Tier 2 `GetName` lowering in the linear suffix
planner (binding reads admitted only with no preceding computed op and no
binding-write op anywhere in the region, guarded as int32 values with
snapshot provenance; TDZ, unresolvable, object-environment, and
non-int32 reads bail out to Tier 0 exactly once) changed no counts:
sole-`GetName` cases were already native through the value-region path, and
the rest remain blocked by binding writes, not-inlinable calls, method
definitions, or pure-load regions. Its measurable effect is in the traces:
the 198 `opcode GetName at pc N is not lowered` Tier 2 refusal entries in
the previous evidence are 0 in the regenerated traces, with the new planner
and differential tests proving the guard path directly. Tier 2
`Declare`+`InitName` pair lowering (a `DeclareBinding` guard anchored at the
region start with empty slots proving the binding does not yet exist;
commit-time revalidation, then exactly-once `declare`+`init_name`;
ECMA-262 §9.1.1.1/§9.1.1.1.4, §6.2.5.8, §14.2.3, §16.1.7) likewise changed
no counts — 877/1,328 with Tier 0 at 1,328/1,328 — because compiled sources
never emit an admissible pair slice today: `InitName` is never the last kept
op with its source as the return register (the deferred-store gate), and
`return x` compiles to a same-name `GetName` after the initializer, which
the pair rules refuse. The reachable-from-compiled-sources ceiling is
therefore currently 0 of the previous 73 sole-`Declare` cases; the admission
is proven correct for hand-built/foreign bytecode by planner and
hand-bytecode differential tests (let/const completion in both strict modes,
TDZ, duplicate declaration, const immutability, with-object bailout, and
exactly-once initializer replay under bailout). In the regenerated traces
the 957 Tier 2 `opcode Declare ... is not lowered` entries are 0; Tier 3's
separate planner still records `Declare` refusals, and no case changed
native status. A compiled helper
or callback counts even when the
enclosing script runs in the interpreter.

Multi-region installation lets active callbacks and fallback
returns run even when another region goes unused or bails out.
`Guard::OwnInt32Property` checks array lengths, populated indices and
arguments elements without invoking getters.

The 309 cases flagged by the parity matrix each had an unavailable tier.
Separate `jit_diff` runs reported zero differences in executed results
against Tier 0, zero unverified emissions and zero tier errors.
[Multi-region tests](../crates/ae-jit/tests/multi_region_differential.rs)
cover callback exceptions, collection under pressure and side effects
during bailout. The [variant traces](EVIDENCE-BUNDLE.md#read-the-execution-states)
show which functions actually ran.

For the 451 cases without native execution, the Tier 3 diagnostic partition
measured over the previous 583-case set no longer applies; re-deriving it
for the current set is follow-up scoping. The saved variant traces in each
evidence report still record the per-case refusal reasons.

Every deoptimized case now identifies either the exact guard exit (`function`, `pc`, and bailout reason) or a compiled helper that the test's early-exit runtime path never entered.

## WebCrypto on `crypto.subtle`

Covered by `ae-js-vm` tests that call the real `ae-storage` primitives, or
that round-trip bytes the primitive produced:

- `digest` for SHA-1, SHA-256, SHA-384, and SHA-512
- `crypto.getRandomValues` and `crypto.randomUUID` (RFC 4122 version 4)
- HMAC `importKey`, `generateKey`, `sign`, and `verify` with SHA-256/384/512
- Symmetric JWK import and export for HMAC and AES-GCM, AES-CBC, AES-CTR,
  and AES-KW. Validation includes the key type, algorithm, key operations,
  use, extractability, and canonical base64url. Export and wrapping consult
  private key permissions even if a script redefines visible properties.
  Import copies key data before algorithm normalization can invoke getters.
  HKDF and PBKDF2 reject non-byte-aligned HMAC derivations.
- AES-GCM `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST vector)
- AES-CBC `importKey`, `encrypt`, and `decrypt` (raw 128/192/256, NIST SP
  800-38A F.2.1)
- AES-CTR `importKey`, `encrypt`, and `decrypt` (16-byte counter, `length`
  1 through 128, NIST SP 800-38A F.5.1 partial-width vector)
- `generateKey` for AES-GCM, AES-CBC, and AES-CTR (128, 192, or 256 bits)
- `exportKey('raw')` for extractable HMAC, AES, HKDF, and PBKDF2 keys.
  RSA-OAEP public keys export `spki` and
  private keys export `pkcs8`. A non-extractable key rejects with
  `InvalidAccessError`. Unsupported formats produce `NotSupportedError` or
  `InvalidAccessError`, and any other format string is a `TypeError`.
- AES-KW `importKey`, `wrapKey`, and `unwrapKey`. Wrapping uses RFC 3394.
  The key being wrapped must be extractable. Integrity failure on unwrap is
  `OperationError`. `generateKey` also accepts AES-KW at 128, 192, or 256
  bits with `wrapKey` and `unwrapKey`.
- HKDF and PBKDF2 `importKey` and `deriveBits` for SHA-256, SHA-384, and
  SHA-512. The HKDF test is RFC 5869 A.1. The PBKDF2 test is one iteration
  of SHA-256 with password `password` and salt `salt`. `length` must be a
  multiple of 8. SHA-1 derivation is `NotSupportedError`.
- `deriveKey` for HKDF, PBKDF2, X25519, and ECDH (`P-256`, `P-384`, `P-521`).
  The derived key is HMAC (SHA-256/384/512) or AES-GCM, AES-CBC, AES-CTR, or
  AES-KW. The base key must include `deriveKey`. The HKDF test signs with the
  first 32 bytes of the RFC 5869 A.1 output. The PBKDF2 test encrypts with
  AES-CBC using the first 16 bytes of the one-iteration vector.
- [Curve key formats](../crates/ae-js-vm/src/exec/subtle_crypto/curves.rs)
  for Ed25519, X25519, ECDSA (`P-256`, `P-384`, `P-521`), and ECDH (`P-256`,
  `P-384`, `P-521`). All support `generateKey`, public import/export as raw or
  SPKI, private import/export as PKCS#8, and
  [JWK](../crates/ae-js-vm/src/exec/subtle_crypto/jwk/curve.rs) (`43`, `64`, and
  `88`-character fixed-width base64url coordinates and `ES256`/`ES384`/`ES512`
  algorithm checks) for either key type. Internal key slots pack `(private, EcCurve)`
  independently of mutable JS properties so script edits to `key.algorithm.namedCurve`
  cannot spoof curve dispatch or JWK export. A private JWK must match its public
  coordinates, and generating a key pair requires a permitted private-key usage.
- **Migrating Ed25519 and X25519 keys**. The `raw` format is now
  public-only. If you previously imported or exported a raw private
  seed, use `pkcs8` or a private `jwk` for both operations. Private
  exports require an extractable key. The [RFC 8410 tests](../crates/ae-js-vm/src/exec/subtle_crypto/curves/tests.rs)
  include complete DER examples. PKCS#8 uses RFC 5208 version 0.
- **Importing NIST EC keys**. PKCS#8 and SPKI imports require canonical DER
  with the matching algorithm and `P-256`/`P-384`/`P-521` named-curve OIDs.
  Mismatched identifiers, compressed/invalid points, and trailing bytes fail import.
- Ed25519 signing and verification cover the RFC 8032 empty-message
  vector. The Rust dependency `ed25519-compact` validates public points.
  AWS-LC performs the signing and signature verification.
- X25519 and ECDH (`P-256`, `P-384`, `P-521`) `deriveBits` validate the peer
  key and shared secret before returning a prefix from 0 through the curve's
  field width (`256`, `256`, `384`, or `528` bits respectively). A partial last
  byte contains the leading requested bits followed by zeros, and a null or
  omitted length returns the full shared secret. Cross-curve, wrong-algorithm,
  or private peer keys reject with `InvalidAccessError`; non-`CryptoKey` peers
  reject with `TypeError`; oversize bit lengths reject with `OperationError`.
- ECDSA signing and verification support all nine `(P-256, P-384, P-521) ×
  (SHA-256, SHA-384, SHA-512)` combinations with fixed-width IEEE P1363 `r || s`
  signatures (`64`, `96`, and `132` bytes), including byte-exact verification of
  the RFC 6979 Appendix A.2.5 `P-256`/`SHA-256` signature over `sample`.
- `RSA-OAEP`, `RSASSA-PKCS1-v1_5`, and `RSA-PSS` with `SHA-256`, `SHA-384`, and
  `SHA-512`. All three algorithms support `generateKey` (2048, 3072, 4096, and
  8192-bit moduli with `Uint8Array` `BigInteger` `publicExponent` `65537`), public
  `importKey`/`exportKey` as `spki` or `jwk`, and private `importKey`/`exportKey`
  as `pkcs8` or `jwk` (`RS256`/`RS384`/`RS512`, `PS256`/`PS384`/`PS512`, and
  `RSA-OAEP-256`/`RSA-OAEP-384`/`RSA-OAEP-512`). `RSA-PSS` enforces `[EnforceRange]`
  `saltLength` across arbitrary byte lengths (`0..=max_salt`), rejecting oversize
  `sign` salts with `OperationError` and resolving oversize `verify` salts to
  `false`. [RSA JWK imports](../crates/ae-js-vm/src/exec/subtle_crypto/jwk/rsa.rs)
  require canonical minimal `Base64urlUInt` components without leading zero
  bytes, reject multi-prime `oth` and partial CRT parameters, and verify CRT
  consistency (`n == p * q`, `d * e ≡ 1`, `dp`, `dq`, `qi`). The `RSA-OAEP`
  decrypt test covers Wycheproof `rsa_oaep_2048_sha256_mgf1sha256` tcId 1
  (empty message) and tcId 12 (invalid padding -> `OperationError`).
- [Key wrapping and unwrapping](../crates/ae-js-vm/src/exec/subtle_crypto/wrap.rs)
  (`wrapKey` and `unwrapKey`) across `raw`, `pkcs8`, `spki`, and `jwk` formats
  using `AES-KW`, `AES-GCM`, `AES-CBC`, `AES-CTR`, and `RSA-OAEP` (including
  wrapping `RSA-PSS`, `ECDSA`, and `ECDH` keys). JWK wrapping and unwrapping
  serialize and parse JSON through the VM's intrinsic serializer and parser so
  script modifications to `globalThis.JSON` cannot intercept key material.

Focused WebCrypto suites pass 48/48 tests in `ae-storage` and 44/44
`subtle_crypto` tests in `ae-js-vm`. Full upstream `/WebCryptoAPI` WPT harness
execution remains open.

## JavaScript heap and native callbacks

The shells, Rust embedder and DevTools use the VM defaults. Each realm
reserves 32 GiB of virtual address space, commits pages on demand and
uses 8 MiB per nursery semi-space. `Embed::with_gc_config` and
`Session::with_gc_config` accept explicit per-session sizes. The
`heap_stats()` snapshots report committed bytes separately from the
reservation and include completed minor and major collection counts.

The [embedder test](../crates/ae-embed/src/lib.rs) runs the following
case on the default heap and on the previous 2 MiB heap with 32 KiB
semi-spaces. Both return 512. The small heap collects during evaluation.
The next evaluation verifies every string in the retained result.

```js
Array.from({ length: 512 }, () => "".padStart(2, "0")).length
```

[`Array.from`](../crates/ae-js-vm/src/exec/exec_eval/exec_ops/array_from.rs)
and the `Array.prototype` iteration methods poll for collection between
iterations. They keep live objects rooted across callbacks, accessors,
proxy traps and constructors, then reload the moved handles. Regression
tests refresh receiver, source, accumulator, argument and output roots for
the callback methods (`map`, `filter`, `every`, `some`, `flatMap`, `forEach`,
lookup and reduce families), the copy methods, `join`/`toString`, `splice`,
`concat`, `sort` and `toLocaleString` under moving collection.

## Live-site rendering breadth

On 2026-12-14 a Tranco top-100 sweep measured the frozen
[`8d4a5b7`](https://github.com/robzilla1738/aux-engine/commit/8d4a5b7f528dacdca74a7f5986dd742601d1b9d4)
release build (`ae-shell-headless` sha256 `ee572681…`, built from a detached
clean worktree) with a 90 s cap per URL: **46 of 100 produced a PNG, 39 were
non-blank** (>2% non-white pixels), 37 carried more than one colour, and 9 were
single-colour canvases (7 white, 2 dark). Total wall 967.9 s, median 1.68 s.
The list is Tranco id `8PNXV` (daily, created 2026-12-13T22:00:02Z, window
2026-11-14 to 2026-12-13); `top-1m.csv` sha256
`df87f69bbdf9de219fce116524326f63cd47c1ed5fca94f278006dd151170480`. Every
claimed render was decoded from disk (chunk CRCs verified, 8-bit RGBA asserted,
all five PNG filters inverted, alpha composited over white), and the decoder
was cross-checked against ffmpeg/libpng on five pages with 0.000000
percentage-point difference.

Of the 54 failures, 46 were the sites' own state: 27 apex names have no address
record (confirmed with the local resolver, `1.1.1.1` and `8.8.8.8`), 6 answered
HTTP 400, 5 404, 3 403, 2 presented a certificate not valid for the name, 1
answered 417, 1 refused the connection, and 1 connect timed out. Eight were
engine-side: four layout refusals (`grid-line: name` on github.com,
`grid-template-columns: auto minmax(0, 1fr)` on amazonvideo.com,
`margin-bottom: none` on astrumu.io, `text-align: justify` on nginx.org), one
paint refusal (rotated/skewed text on baidu.com), and three 90 s cap hits
(cloudflare.com and office.com CPU-bound, azure.com idle on subresources).
Two of the listed pages render past 90 s when allowed (azure 141 s, office
96 s); cloudflare was still running at 300 s. Site content also moves between
runs: a minimal page with `grid-template-columns: auto minmax(0, 1fr)` renders
at HEAD, so that specific sweep failure is not reproducible independently of
the site's A/B CSS.

The second repair batch removes four of the five engine refusals:

- **Margins and sizes have distinct grammars.** `margin-*`, insets and offsets
  accept `auto | <length-percentage>`; intrinsic sizing keywords and `none`
  are rejected at parse time instead of reaching layout (CSS Box Model 3 §1,
  CSS Sizing 3 §4.1). `width`/`height`/`min-*` accept the intrinsic keywords,
  only `max-*` accepts `none`, and `text-decoration-thickness` accepts
  `auto | from-font | <length-percentage>` (CSS Text Decoration 4 §2.4). The
  previous shared grammar accepted `margin-bottom: none` and then aborted the
  page in layout; the declaration is now dropped like any other invalid value.
- **`text-align: justify` is implemented, not aliased to start.** Justified
  lines expand their word separators to the line box; a line with no spaces
  uses inter-character spacing (`text-justify: auto`); the last line of a
  block and a line ended by a forced break stay start-aligned (CSS Text 3
  §7.3). A trailing collapsible space that is trimmed off the painted line
  still counts as a word separator, so such a line is not letter-spaced.
  Unit tests pin the exact glyph positions on justified, last, and
  pre-`<br>` lines.
- **Unknown named grid lines resolve against the implicit grid.** Per CSS
  Grid 1 §8.3, a `<custom-ident>` that names no line treats every implicit
  line as carrying that name; the item lands on the first implicit line after
  the explicit grid, and `span <n> <unknown-name>` becomes an ordinary span.
  This matches `grid-placement-unknown-named-area-001` and Chromium's measured
  placement (verified side by side in Chromium 1234 for the same markup).
  A subgrid clamps such an item to its own span.
- **Rotated and skewed text paints vector outlines.** `TextProvider` gained
  `glyph_outline`; runs whose transform is not a positive uniform axis-aligned
  scale fill the face's glyph outlines in the run's transformed space instead
  of refusing. Decorations lower to transformed quads (solid and double) or
  transformed dash quads (dotted/dashed); wavy decorations already built a
  path. Plain text still uses the glyph atlas. Unit tests lower a 90-degree
  run and a rotated underline and assert `FillPath` commands plus painted ink.

Measured on the current debug build at 1280 CSS px (not the frozen release
binary, so these are existence/shape receipts, not timing):

| page | result | was |
| --- | --- | --- |
| nginx.org | 1280x2501, 461,274 B | `unsupported layout value text-align: justify` |
| astrumu.io | 1280x154, 15,030 B | `unsupported layout value margin-bottom: none` |
| baidu.com | 1280x692, 42,605 B | `rotated/skewed text requires per-run glyph outline rasterization` |
| github.com | 1280x10606, 413,900 B | `unsupported layout value grid-line: name` |

Honest remaining gaps: the three 90 s cap pages still exceed the sweep budget
(incremental style invalidation and subresource scheduling are the open perf
items), the amazonvideo grid value is not independently reproducible at HEAD,
and the top-100 numbers above belong to `8d4a5b7`, not to this tree, so a fresh
sweep on this commit is still owed.

On 2026-12-14 a 30-URL sweep of real sites through
`ae-shell-headless render <url> <out.png>` measured the starting point
honestly: **2 of 30 produced a PNG and 0 of 30 produced non-blank content.**
The sweep used a 90 s per-URL cap and recorded every stderr verbatim. The
failure classes were:

| Count | Signature | Cause |
| ---: | --- | --- |
| 12 | `layout failed: unsupported layout input element: img` | any `<img>` without decoded pixels (SVG, JPEG/GIF/WebP, missing, or `srcset`-only) aborted the whole page |
| 5 | killed at 90 s (mostly subresource latency) | synchronous one-at-a-time fetches |
| 4 + 1 + 1 | `HTTP 403/401/404` | server verdicts (403/401) and one request-header gap (`crates.io` 404 on `Accept: */*`) |
| 2 | `unsupported layout value svg length: 1em` | SVG font-relative length |
| 4 | `border-*-width: 0`, `left: auto`, `float: flex-item`, `justify-content: center`, `word-break: break-word` | valid CSS the formatter refused |

Both "successful" PNGs were effectively blank: `amazon.com` answered `202`
with a zero-byte body, and `reddit.com` painted a single loading spinner.

The first repair batch (the image/network slice) addresses the fatal classes:

- **An `<img>` never aborts the page.** A source-less, alt-less image stays a
  0x0 spacer (unchanged); an image with `width`/`height` attributes uses
  them; alt text lays out inside the replaced box (WHATWG HTML §4.8.4.3.4,
  §4.8.4.4, §15.5.1.1); an image with neither keeps a 16x16 placeholder.
  `srcset` supplies the source when `src` is absent (first candidate; see the
  gap note).
- **HTTP request defaults** are browser-shaped for document-like GET/HEAD
  requests (`Accept:
  text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8`,
  `Accept-Language: en-US,en;q=0.9`, RFC 9110 §12.5.1/§12.5.4); explicit
  caller headers still win, and no `Accept-Encoding` is advertised because no
  response coding is decoded yet. `crates.io` now returns 200/5,714 bytes and
  renders 1024x720 instead of 404/0.
- **Fixed-position boxes stay viewport-anchored while scrolling** (CSS
  Position 3 §3.5): after the scroll translate, fixed subtrees shift back by
  the offset.
- Widget controls are no longer fatal (previous section), which also removes
  the `input` class from the sweep.

- **Image decoding now covers the real web.** [`ae_codec::decode_image`](../crates/ae-codec/src/image.rs)
  sniffs PNG, JPEG, GIF, and WebP: baseline and progressive JPEG with EXIF
  orientation 1–8 (and a typed refusal for CMYK/16-bit), the first GIF frame
  composited on a transparent canvas with palette transparency, and static
  lossy/lossless WebP with alpha. The codec dependencies are pure Rust
  (`jpeg-decoder` 0.3.2, `gif` 0.14.2, `image-webp` 0.2.5; all MIT OR
  Apache-2.0) and pass the existing `deny.toml` allowlist unchanged. A 16 MiB
  RGBA cap and per-decoder memory limits reject declared-but-huge frames
  before allocation (`OversizedImage`). Ten fixture tests assert exact pixels,
  including a JPEG ICC APP2 profile and an Exif-6 rotated image whose
  dimensions swap to 4x8. SVG rasterization is still open; an `<img>` whose
  source is SVG renders its alternative presentation.
- **The page script lifecycle is real.** Dynamically inserted `<script>`
  elements run once at the next safe boundary (the realm cannot re-enter
  itself from a DOM mutation callback), `defer` scripts run in document order
  before `load`, `async` runs at its end tag, inline `defer` runs immediately,
  `document.currentScript` is the executing element and `null` outside, and
  `load`/`error` events fire on the element. Module scripts and non-JavaScript
  types are counted as skipped, never run as classic. Five integration tests
  cover dynamic inline/external, once-only across moves, defer order, async,
  module skipping, and currentScript. Gaps: no module graph, no
  `document.write`, async has no out-of-order ready queue (loaders are
  synchronous), and a script inserted inside a shadow root evaluates with
  `currentScript === null` and no `error` event.
- **Inline event handler content attributes run.** `onclick`, `oninput`,
  `onsubmit`, `onload`, `onerror`, `onkeydown`, and the rest of the 30-type
  set compile from the attribute to a global-scope function at dispatch time,
  run in the bubble/AT_TARGET phase with `this` and `event`, honor a `false`
  return as `preventDefault`, and keep going after a throw (the throw is
  recorded). Setting or removing the attribute replaces or clears the cached
  function, and a per-dispatch source check catches `Attr.value` writes. Gaps:
  IDL `element.onclick = fn` is not dispatched (only content attributes), the
  handler scope has no `with(document)` element chain, and window-target
  handler slots keep their existing load-path behavior.
- **Forms submit.** [`ae_dom`](../crates/ae-dom/src/forms/submission.rs)
  builds the entry list (WHATWG HTML §4.10.22.3/§4.10.22.4) for text, number,
  date/time, checkbox, radio, select, textarea, hidden, file, and image
  submitters, with `formaction`/`formmethod`/`formenctype`/`formtarget`
  overrides, GET query replacement, urlencoded and `text/plain` bodies, and a
  typed `MultipartUnsupported` refusal that never sends an empty body.
  `InteractiveBrowser::click_at` turns a submit button into a navigation and
  `submit_focused_form` runs implicit submission for Enter; POST navigations
  fetch through `net_loader::fetch_document_post`. Three `ae-shell` tests
  prove a GET query, Enter in a text field, and a POST that a real local HTTP
  server receives as `q=abc` before the response document loads. Gaps:
  constraint validation, multipart, `dirname`, image-button pointer
  coordinates (always `(0,0)`), and `mailto:` composition are not implemented.
- **Request defaults match a browser** (see the HTTP bullet above), which is
  what let `crates.io` render.

- **Typed CSS refusals no longer abort real pages.** Every value below was
  reproduced from a live top-100 site and is now handled with a spec citation
  and a unit test: unitless zero lengths compute to `0px` (CSS Values 4 §5.1);
  `left/right/top/bottom: auto` resolves as no inset without a static position
  (CSS Position 3 §3.1); `float` is ignored on flex and grid items (CSS
  Flexbox 1 §4, CSS Grid 1 §6); `float`/`clear: inline-start|inline-end` map
  through the inline direction (CSS Logical Properties 1 §3.2); font-relative
  SVG lengths (`em`, `rem`, `ex`, `ch`, …) resolve against font metrics
  (CSS Values 4 §5.1.1); grid `justify-content`/`align-content`
  `center|end|space-between|space-around|space-evenly` distribute tracks (CSS
  Box Alignment 3 §5.2); `span` on both grid placement lines uses the start
  span (CSS Grid 1 §8.3.1); `min()/max()/clamp()/calc()` are valid grid track
  breadths; `word-break: break-word` is the `overflow-wrap: anywhere` alias
  (CSS Text 3 §5.2); `hyphens: auto` without a dictionary inserts no breaks
  (CSS Text 3 §5.4); `text-wrap: balance` falls back to normal wrapping (CSS
  Text 4 §5.2); and an absolutely positioned auto-height flex/grid box is laid
  out once to measure its content and re-solved (CSS 2.2 §10.6.4). The
  acceptance set — apple.com, linkedin.com, figma.com, bbc.com/news,
  developer.mozilla.org, vercel.com, python.org, microsoft.com,
  en.wikipedia.org, x.com — now has **no remaining CSS-value refusal**.
- **Timer bookkeeping no longer holds stale garbage-collected pointers.** A
  live site crashed the script host with `invalid, freed, or pending-sweep GC
  pointer`; the reduced repro is one `setInterval` callback allocating past
  the nursery capacity. The timer pump kept its queue as a bare `Val` (a
  compressed pointer) across `call_value`/microtask drains, which can scavenge
  and relocate the queue, and `timer_schedule` stored a handler pointer
  captured before `ToNumber(delay)` could run page `valueOf`. Both now pin
  through `with_native_roots`/`NativeSlot` and reload after every safepoint
  ([`timers.rs`](../crates/ae-js-vm/src/exec/timers.rs)). Two regression tests
  reproduce the original pointer fault on the pre-fix code; microsoft.com now
  renders 1024x899.

The same 30-URL sweep re-run on the final tree of this batch (same URLs,
120 s cap, debug binary, 2026-12-14) measured **21 of 30 URLs producing a PNG,
18 of them with more than 2% non-white content** (the starting point was 2
rendered and 0 non-blank):

| URL | Size | Non-white | Wall |
| --- | --- | ---: | ---: |
| crates.io | 1024x720 | 99.97% | 5.8 s |
| netflix.com | 1024x9427 | 100.00% | 19.4 s |
| discord.com | 1024x7201 | 99.73% | 103.7 s |
| apple.com | 1024x8481 | 98.05% | 19.6 s |
| microsoft.com | 1024x899 | 83.75% | 14.5 s |
| python.org | 1024x3242 | 73.73% | 21.3 s |
| rust-lang.org | 1024x6288 | 61.96% | 14.2 s |
| linkedin.com | 1024x11272 | 49.79% | 16.3 s |
| bbc.com/news | 1024x9819 | 47.56% | 25.1 s |
| developer.mozilla.org | 1024x3208 | 46.30% | 11.0 s |
| stripe.com | 1024x21564 | 43.64% | 77.8 s |
| en.wikipedia.org | 1024x10443 | 27.44% | 73.0 s |
| slack.com | 1024x11257 | 22.72% | 80.1 s |
| amazon.com | 1024x48 | 19.33% | 18.7 s |
| theguardian.com | 1024x29041 | 18.07% | 91.1 s |
| vercel.com | 1024x13241 | 15.08% | 74.3 s |
| news.ycombinator.com | 1024x1005 | 12.38% | 3.2 s |
| x.com | 1024x857 | 8.59% | 9.8 s |
| reddit.com | 1024x736 | 1.73% | 1.0 s |
| lobste.rs | 1024x2581 | 0.22% | 3.7 s |
| figma.com | 1024x29790 | 0.00% | 40.9 s |

The nine remaining URLs are two classes: **four 120 s timeouts**
(`github.com`, `cloudflare.com`, `notion.so`, `youtube.com` — script/style/
layout-bound, not network: the parallel prefetch removes 0.7–10.7 s of network
from renders that still take minutes) and **five server walls**
(`stackoverflow.com`, `nytimes.com`, `npr.org`, `ebay.com` answer 403 to this
client; `reuters.com` answers 401 — reproducible with plain `curl`). figma
lays out a 29,790 px document but paints blank (1,313/1,595 elements render,
only 3 text fragments survive paint, and its JS bundles never load: 16
resource failures), which is a hydration/paint investigation, not a typed
refusal; reddit and lobste.rs render loading/placeholder states.

- **Dynamic images work.** `HTMLImageElement` now installs `src`, `alt`,
  `srcset`, `width`, and `height` as reflected accessors (WHATWG HTML §4.8.4,
  Web IDL `unsigned long` conversion for the dimensions), so
  `document.createElement('img'); img.src = url; body.append(img)` creates a
  request the renderer's prefetch and layout see. The network-prefetch test
  now uses `image.src` rather than `setAttribute`. `new Image()` and
  `naturalWidth/naturalHeight/complete` are still missing, as are other
  element-reflected URL members (`link.href`, `script.src` beyond the label
  bridge).

Remaining gaps this section records rather than hides: SVG image
rasterization, descriptor-based `srcset` selection, the native-window startup
cost, the incremental style cascade (a single frame can still outrun the pump
budget when its rAF callback mutates a huge document), and the `Image`
constructor.

## Offline and network rendering
The [offline resource loader](../crates/ae-runtime/src/dom/stylesheets.rs)
resolves relative URLs from the document directory. A document under
an explicit server root can reference sibling directories inside it.
Without a matching server root, relative assets stay under the document
directory. The loader checks the resolved filesystem path before reading.
A leading slash uses the configured server root.

`ae-shell-headless render <http-or-https-url> <out.png>` fetches the main
resource through `HttpClient`. Redirects are followed. The status must be
200–299 and the content type must be HTML. The body is decoded with
`ae-encoding` (BOM, transport charset, then the HTML prescan). Subresource
URLs resolve against that final URL.

Classic scripts run once before `load`. The renderer resolves stylesheets,
images, and `@font-face` files before `load` and again after the animation
frames, reusing cached resources. A bad scheme, a
non-success status, a rejected content type, or a transport error is stored
on the page. The missing bytes are not replaced with a blank image, an empty
sheet, or another font. Filesystem renders are unchanged.

[The network test](../crates/ae-shell-headless/tests/network_page.rs) serves
a local page with external CSS, a script, an image, and a webfont. Two `render_url` runs and the CLI PNG match
[the network golden](../crates/ae-shell-headless/tests/golden/network-page.png).
An earlier run rendered `https://example.com/` to a non-empty PNG. A non-HTTP URL, a non-HTML type, and a 404 document
fail the render. This does not accept a roadmap node.

## CSSOM and hit testing

[Live CSSOM](../crates/ae-js-vm/src/exec/cssom.rs) exposes constructible `CSSStyleSheet` (`replaceSync`, `replace`), `Document` and `ShadowRoot` `adoptedStyleSheets`, `CSSStyleRule`, `CSSMediaRule`, `CSSSupportsRule`, `CSSContainerRule`, `CSSLayerBlockRule`, `CSSLayerStatementRule`, `CSSScopeRule`, `CSSStartingStyleRule`, `CSSKeyframesRule`, `CSSKeyframeRule`, `CSSFontFaceRule`, `CSSNestedDeclarations`, `CSS.supports` / `CSS.escape`, `Window.matchMedia`, CSS Typed OM `Element.prototype.computedStyleMap()` (`StylePropertyMapReadOnly` and `CSSStyleValue`), `:visited` privacy suppression, variadic `color-mix()` with CSS Color 4 §13.2 constant-L/H Oklch gamut mapping (`srgb` and `display-p3`), manual slot assignment (`HTMLSlotElement.prototype.{assign,assignedNodes,assignedElements}`), tree-scoped shadow `@font-face` and `@keyframes` (`Element.prototype.getAnimations()`), and `SVGTextContentElement` `getNumberOfChars()` / `getStartPositionOfChar()` across `display: contents` `<tspan>` children.

[CSSOM View reads](../crates/ae-runtime/src/dom/hit_test.rs) use the
headless renderer's viewport, linked and adopted sheets, scoped `@font-face` faces, and intrinsic image
sizes, with two-pass `@container` size query layout. The standalone runtime defaults to 1024×768. Geometry reads
rebuild layout from the current tree, falling back to inline text fragment bounds for `display: inline` elements. [Tests](../crates/ae-runtime/tests/hit_test.rs)
check padding-edge offsets, style changes and closed shadow boundaries.
[`getClientRects()` tests](../crates/ae-runtime/tests/client_rects.rs)
cover indexing, iteration, snapshot lifetime and anonymous boxes.
`elementFromPoint` hit-tests `::before`/`::after` boxes onto their originating element, skips `pointer-events: none`, and retargets shadow hits, while pointer movement updates flat-tree `:hover` across slots and shadow hosts.
Table row groups, scroll offsets, transforms and fragmentation still need geometry coverage.

`goal/batch-hittest` (`415c55ef00`) is the older branch those methods were
taken from. Do not merge that commit again.

## Interactive shell and multi-surface replay

[Run the replay locally](../README.md#replay-a-browser-session) to inspect the trace.

[`ae-shell`](../crates/ae-shell/src/lib.rs) (`ae-shell replay --surface
macos|wayland|headless [--renderer <bin>] [--json]`) replays a canonical eight-step
interactive journey across `macos:layer-0`, `wayland:surface-0`, and
`headless:1024x768`: site-per-process renderer assignment from the spare pool,
cross-site out-of-process child frame (`OOPIF`) attachment and storage-partition
isolation, hit testing, keyboard focus and form editing, selection highlight and
document clipboard copy, live accessibility-node-to-`NodeSlot` geometry bounds
([`Embed::accessibility_tree_with_slots`](../crates/ae-embed/src/lib.rs)),
`BFCache` back/forward restoration, and clean renderer crash recovery (`13`
passed and 1 ignored `ae-shell` tests including CLI subprocess verification
and window argument parsing, `17/17` `ae-embed` tests, and `9/9` `ae-kernel`
tests). Native Wayland window event loops and Linux host CI runs remain open.

Native macOS window (display-only v1, 2026-12-13): the new Tier 1
[`ae-appkit`](../crates/ae-appkit/src/lib.rs) crate (workspace crate 54; its
own ledger entry, then 25/25 unsafe blocks, all in its FFI module with per-block
safety proofs; existing budgets unchanged) backs
`ae-shell window <file.html> [--timeout-ms N]` on macOS/aarch64. It renders
the page through the existing headless pipeline, presents the pixels in a
real titled NSWindow (CALayer/CGImage upload), pumps events with a deadline
instead of `[NSApplication run]`, and exits cleanly on timeout or window
close, printing a receipt (`frames_presented`, `close_reason`). v1 did not
deliver input beyond closing the window, and a resize re-presented the same
frame without re-rendering. Other platforms return a typed unsupported error (exit
nonzero) rather than pretending to open a window. Measured on macOS arm64: a real GUI run created a 1024x768 window titled with the page
name, presented 1 frame, and exited 0 on timeout; comparison of the window
capture against the headless golden matched in the interior (0 differing
pixels away from the 1px block boundaries). The GUI smoke test is
`#[ignore]`d because headless CI has no guaranteed WindowServer: it is a
manual gate, not a CI pass.

Window input v2 (2026-12-13, `a355a7ad7`): the pump classifies mouse down/up,
printable key-down, and scroll-wheel events inside the content area and counts
them on the receipt. A click focuses the window only (no DOM click dispatch
yet). Printable typing appends text (no caret, backspace, or IME). Scroll
updates state only (no visual scroll yet). Resize re-renders at the new
content size and presents at point size. The ledger entry is now 29/29: four
input wrappers (`send_usize0`, `send_point0`, `send_f64_0`,
`send_u16_1_usize`) under the owner-delegated exception. `EventCounts::record`
is compiled for the macOS arm64 pump and for tests.

Window input v3 (2026-12-14, `65a0e3589`) added a live browsing loop.

- **Host mouse events are real DOM events.** `Realm::fire_dom_mouse_event`
  ([`dom_event.rs`](../crates/ae-js-vm/src/exec/dom_event.rs)) constructs a
  trusted `MouseEvent` (UI Events §3.2/§5.3) with `bubbles`, `cancelable`,
  `composed`, the host's `clientX`/`clientY`, `button`, `buttons`, and
  `detail`, dispatches it over the WHATWG DOM §2.9 path, drains the microtasks
  its listeners queued, and returns `!defaultPrevented`. Non-finite
  coordinates become 0 rather than leaking `NaN`. `Event.composed` is now a
  real getter (WHATWG DOM §2.9) — it was missing before.
- **Clicks activate.** `InteractiveBrowser::click_at` dispatches
  `mousedown` → focus default action → `mouseup` → `click` at the hit
  element and returns `ClickOutcome { hit, navigation, activated }`. A
  checkbox toggles, a radio checks (WHATWG HTML §4.10.5.1.14/§4.10.5.1.15),
  and the nearest `a`/`area` with an `href` resolves against the frame URL
  (WHATWG HTML §6.5, §4.5.1). `http`, `https`, and `file` are followed;
  `javascript:`, `mailto:`, and unknown schemes are refused without execution.
- **Navigations are real.** `InteractiveBrowser::navigate_to_url` fetches
  `http`/`https` documents through the headless network loader (redirects
  followed, HTML content type required) and reads `file` documents from disk,
  then commits a `SessionHistory` load with the existing process-per-site
  reassignment and `BFCache` rules.
- **Page scripts run in the same realm the clicks dispatch into.**
  `Embed::run_document_scripts` evaluates the document's classic scripts in
  tree order (inline and external), then publishes named element ids
  (WHATWG HTML §7.3.3) and fires `load`. Module scripts, data blocks, and
  scripts inside `<template>` are skipped and counted. External script MIME
  acceptance now follows the HTML spec's JavaScript MIME type list instead of
  only `text/javascript` (WHATWG HTML §4.12.1), and
  `net_loader::fetch_script` exposes the same gated fetch.
- **Scrolling is visual.** `RenderOptions::scroll` selects a viewport-clipped
  presentation: layout receives the offset (so `position: sticky` resolves
  against it, CSS Position 3 §3.4), the fragment tree is translated by
  `(-x, -y)`, the canvas is exactly the viewport, and the offset is clamped
  to the document's scrollable extent (CSS Overflow 3 §3). `render_live_document`
  reads the live document's own scroll offset, so a window always presents
  what the document says. The window's wheel handler negates
  `NSEvent.scrollingDelta` (content motion, the `NSScrollView` rule).
- **Editing got a delete key.** DEL/backspace edits the focused
  `input`/`textarea` value or the last text node of a `contenteditable` host;
  Tab moves focus; the receipt reports `navigations`, `navigation_failure`,
  `scripts_executed`, and `script_errors`.

Honest limits of v3: there is no caret movement, selection-aware delete, IME,
or clipboard in the window; inline `on*` content attributes are not compiled
into handlers (only `addEventListener` listeners run); module scripts have no
loader graph; fixed-position boxes translate with the scrolled content rather
than staying viewport-anchored; there is no scrollbar, focus ring, hover
dispatch, `pointer*` event, form submission, or back/forward UI; a
same-document `#fragment` animation is not turned into a scroll; the stored
scroll offset is clamped at paint time, so CSSOM `scrollY` can exceed the
scrollable extent; a window navigation blocks the pump while it fetches; a
navigation keeps the same JavaScript realm globals (`Embed::load_html`
semantics) instead of creating a fresh window.

User-facing surfaces now use the host's real fonts: the native window's page
and chrome renders and the `ae-shell-headless render` CLI set
`RenderOptions::system_fonts`, so `sans-serif`/`serif`/`monospace` resolve to
system faces and text looks like a browser. Conformance renders (WPT reftests,
`wpt_dom_runner`, Test262, all in-tree goldens) keep the deterministic builtin
faces because the flag defaults to `false`; `system_fonts.rs` asserts that the
system path paints real ink and that the builtin path stays reproducible
byte-for-byte. No golden was regenerated or widened.

The window is now clock-driven: `run_until_closed_with_idle` calls an idle
callback after every 16 ms pump slice, and the shell uses it to run page
timers and `requestAnimationFrame` callbacks (`Session::tick` →
`Embed`/`WebView`/`InteractiveBrowser`), advance the document transition
clock, apply coalesced wheel deltas, and present a frame when anything moved.
A wheel burst is therefore one scroll and one repaint per slice, not one
repaint per event, and pages animate without input. Measured on macOS arm64: a
`requestAnimationFrame` demo received **6 presented frames over 2.5 s with
`events_handled=0`**, and the capture shows the box mid-colour-cycle (green)
with system-font text ([capture](../evidence/native-window/idle-animation.png)).
The manual `binary_window_presents_idle_animation_frames` gate asserts the
frame count and script execution on a real WindowServer. Honest limit: the
repaint is coalesced but still a full viewport raster; damage-region band
blitting is the next step, and a page whose single animation callback
mutates the DOM still pays one whole-document cascade per slice.

Startup and first-frame latency (measured on macOS arm64, release
build, 2026-12-14): `ae-shell-headless render` of a small local document is
**10–20 ms** wall in steady state (five runs: 0.02, 0.02, 0.02, 0.01 s; 0.44 s
on the first cold run) and 110 ms in the debug build. The native window's
cold path is **~0.3 s to first frame** in release (total process wall
0.48–0.52 s with a 200 ms pump; 1.09 s on the first cold run) and ~1.4 s in
debug. The headless startup target (<150 ms) is met by the renderer path; the
window path is not yet, and the cost is the sandboxed `ae-renderer` process
spawn plus `NSWindow`/layer setup, not parsing or layout. A pre-warmed spare
renderer shared across the first window is the next reduction.

The [native toolbar](../crates/ae-shell/src/window_chrome.rs) uses a `#f4f4f5` page tint, translucent-white
capsule tabs (9 px radius) where the active tab is a raised white pill,
monochrome circle toolbar buttons, and an 18 px capsule address field with a
10% black hairline that becomes a `#3b82f6` brand ring while editing; text is
Geist-token sizes/weights rendered through the system sans face (Geist itself
is not bundled; the tokens name system-ui for that case). Native UI text uses
the system-font path enabled below, while conformance renders keep the
builtin faces. A per-window capture of the result is
[here](../evidence/native-window/aux-style-chrome.png). The chrome is still
engine-rendered HTML, so the palette, radii, and spacing are ordinary CSS
tokens that unit tests pin (`chrome_render.rs`) rather than AppKit drawing.

Keyboard focus is visible, with modality: the UA sheet paints a 2 px
`:focus-visible` ring (CSS UI 4 §3.3) only when the document records keyboard
focus (`InteractiveBrowser::tab_next`/`tab_prev` set it; a pointer click and
`element.focus()` from script clear it, Selectors 4 §8.2). Author `outline`
rules still win. `focus_ring.rs` asserts the ring paints on keyboard focus,
does not paint for script focus (the `css-shadow`
`interaction-with-nested-pseudo-class` reftest depends on that), and that an
author override replaces it.
- **No layout refusal aborts a page any more.** An absolutely positioned
  descendant whose nearest positioned ancestor generates no box (a box-less
  `transform`/`filter` ancestor, a relative split inline, a fragmented
  containing block) now places against the nearest box containing block where
  the box tree can represent it, and is otherwise skipped and **counted**:
  `LayoutResult::dropped_out_of_flow` flows into
  `RenderDiagnostics::dropped_out_of_flow` and the renderer's status note. A
  relative split inline uses the union of its first and last padding boxes
  (CSS Position 3 §2.1); a box-less ancestor is never claimed as a containing
  block (CSS Display 3 §2.5). `content: ""` and `content: "2"` on an element
  project text (CSS Generated Content 3 §2) instead of refusing. Netflix now
  renders 1024x9427 (289,372 bytes, 618 fragments, 10 scripts) and stripe no
  longer fails on out-of-flow placement; its next refusal is a separate
  subgrid auto-placement case (`grid-column: occupied`) handled under the CSS
  work item below.
- **The rendering pump no longer restyles per frame.** `update_rendering`
  cascaded the whole document after every frame; the renderer pumps 32 frames,
  so a render did 33 full cascades. A shared `StyleInvalidation` between the
  realm and its DOM host now records exactly what can change selector matching
  or declarations (tree/attribute changes, innerHTML, shadow attach, slot
  assignment, focus/hover, control state, CSSOM and adopted sheets, animation
  samples), text-only edits dirty layout but not style unless they flip
  `:empty`, and a pass runs only when dirty or a transition is running. A
  32-frame pump now performs **one** cascade instead of 32, with byte-identical
  output. Release-build before/after on the same tree: local 2,000-element rAF
  page 0.51 s → 0.21 s; stripe.com **75.9 s → 18.3 s** (1024x21564 PNG, 42.8%
  non-white, exit 0 — it previously exceeded a 180 s cap); wikipedia
  **14.2 s → 6.1 s** (1024x7399, 76.6% non-white). `sample` showed 3,096
  main-thread cascading samples in a 4 s window before and 284 in one style
  pass after. Tests assert `style_builds() == 1` after a 32-frame pump, one
  build per coalesced mutation burst, layout-only text edits, and transition
  sampling while running.
- **CSS animations run on the document timeline.** Style resolution sampled
  every `@keyframes` animation at t=0, so an entry animation that begins at
  `opacity: 0` left its content invisible forever. The resolver now threads an
  animation time through `ScopedBuildOptions` and `evaluate_active`, honouring
  delay, iteration count, direction, fill mode, and play state; the renderer
  passes the document clock after its 32-frame pump. A local fade-in now
  paints at its real intermediate opacity and figma.com's hydration animations
  have a timeline to land on. A `css_animation_timeline` test pins the
  end-to-end paint.
- **Subresources fetch in bounded parallel with typed deadlines.** Independent
  images, stylesheets, fonts, and scripts are prefetched by 6 workers into the
  existing cache (network phase 2–4x faster on the measured sites), while
  parser-blocking scripts, stylesheet application order, and `@import` chains
  stay strictly ordered. Each fetch has a 10 s budget and each prefetch phase
  a fresh 45 s network window (script/style time no longer starves resources),
  and an expired fetch is recorded as `ResourceFailureReason::Deadline`
  (`resource_timeouts` in diagnostics) rather than a silent blank. A local
  concurrency/bound test, a hanging-resource test, an ordering test, and a
  fresh-budget-after-slow-script test cover it. This does **not** by itself fix
  the remaining timeouts: their time is in scripts, style, layout, and raster,
  not the network (measured breakdown in the report).
- **Rasterizer and pump costs came down again after the sweep.** The CPU path
  fill now builds per-sub-scanline active-edge buckets instead of evaluating
  every segment at every sample (bit-identical output, verified by the GPU
  comparison tests); `blur()` uses sliding-window box passes (O(1) per pixel,
  was O(radius) per pixel); and the CLI sets a 2 s animation-pump budget so a
  page with expensive `requestAnimationFrame` callbacks produces a bounded
  snapshot while conformance renders keep the deterministic full 32 frames.
  youtube.com, previously a 120 s timeout, now renders 1024x15096
  (548,789 bytes) in 108.7 s under a 180 s cap. The pump budget is checked
  between frames, so a page whose single `requestAnimationFrame` callback
  mutates the DOM and forces a whole-document cascade can still exceed it:
  notion.so is exactly that shape (a sample lands inside one
  `run_style_pass` after 30 s). Incremental style invalidation — feeding
  `ae-style`'s invalidation output into a per-element cascade — is the next
  performance item, not a threshold to raise.

- **No paint-side refusal aborts a page either.** Three gaps that
  previously failed the whole render now degrade with a stated behaviour: a
  glyph the face maps but has no outline for (a space, or an inkless face
  entry) paints nothing instead of failing the run; a frame (`iframe`,
  `embed`, childless `object`) without a bitmap occupies its UA replaced box
  (300x150, or its `width`/`height` attributes, CSS 2.2 §10.3.2) instead of
  refusing; `filter: blur()` is a real Gaussian layer filter (Filter Effects 1
  §8.3) implemented as three box passes in the CPU rasterizer; and a variable
  face without variation coordinates in the glyph atlas draws its default
  instance, counted as `RenderDiagnostics::variable_font_glyphs`. Discord now
  renders 1024x7201 (1,638,928 bytes) and theguardian.com 1024x28916
  (1,678,893 bytes).
- **Dotted, dashed, double, and wavy text decorations paint their UA
  patterns.** The paint lowering implemented every style but began with an
  over-broad `style != Solid` refusal, so a dotted underline aborted the whole
  page (the wikipedia failure after the layout fixes). Two pixel tests cover
  the patterns and the double stroke.
- **Subgrid auto-placement clamps instead of refusing**
  (`grid-column: occupied`): items wrap to the next subgrid row with the
  auto-placement cursor rules of CSS Grid 1 §8.5 inside the subgrid span
  (CSS Grid 2 §9.2), with a failing-first geometry test.
- **`img` dimension attributes are presentational hints.** `width`/`height`
  (including percentages) map to the `width`/`height` properties at the start
  of the author origin (WHATWG HTML §15.5.1.1, CSS Cascade 5 §6.4.4), filling
  only an author-unspecified `auto` axis; an author declaration wins. Before
  this, every sized image rendered at its intrinsic pixel size, which broke
  real pages whose images carry attributes. `image_formats.rs` now proves the
  full pipeline for PNG/JPEG/GIF/WebP: decode through the page loader, paint
  the decoded colors, honor the dimension hint, and let an author override
  win.

Native browser chrome (2026-12-14): the window now has a tab strip, back,
forward, reload, and an editable address bar. The chrome is engine-rendered
HTML (`ae_shell::window_chrome::chrome_html`) rasterized with the same
pipeline as the page and composited above it, not an AppKit control set:
[`window_chrome.rs`](../crates/ae-shell/src/window_chrome.rs) owns the layout,
hit regions, HTML escaping, and address parsing as pure functions with unit
tests; [`window_ui.rs`](../crates/ae-shell/src/window_ui.rs) owns the session
(one `InteractiveBrowser` per tab, each with its own partition and
site-isolated renderer), input routing, and compositing. Address input resolves
`http`/`https`/`file` URLs and host-like names with an `https://` prefix,
refuses `javascript:`/`data:`/`mailto:` and unknown schemes, and refuses to
invent a search provider. Back/forward traverse the tab's `SessionHistory`
(restoring from `BFCache` when persisted); reload re-navigates the current URL;
`+` opens a blank tab with the address bar focused; `x` closes a tab (never the
last one). Measured on macOS arm64 (backing scale 2): a run with two
file tabs created a 1024x768 window (68 px chrome, 700 px page), presented one
frame, ran the page script once with zero script errors, and a per-window
capture showed the active tab white and the inactive tab grey, the address bar
white across its width, three toolbar buttons, and the page's orange link and
blue banner below the chrome ([capture](../evidence/native-window/chrome-two-tabs.png)).
The live-document capture and a script-mutation capture (a `<script>` restyles
a block and rewrites its text, visible as "SCRIPT RAN" on green) are in the
same directory; the earlier proof run's receipts reported
`frames_presented=1`, `scripts_executed=1`, `script_errors=0`, and
`backing_scale=2`. The test host denied synthetic
`CGEvent` input (macOS accessibility permission), so chrome clicks and keyboard
editing are proven by the hit-test/address unit tests and the live-document
integration tests, not by a GUI input recording; there is no IME, no caret
movement in the address bar, no tab reordering or drag, no favicons, no
keyboard shortcuts (`Cmd+L`, `Cmd+T` need modifier flags the pump does not
carry yet), and the address bar truncates rather than scrolls.

Linux clippy/test fixes landed with this batch: the `ae-sandbox`
`manual_is_variant_and` rewrite (in code macOS clippy never lints), cfg gates
for Apple-only `ae-text` helpers and an `ae-raster` test import, a cfg-scoped
`unnecessary_wraps` allow in `ae-shell`, and x86_64 cfg fixes for
`ae-jit`/`ae-testing` tests (AArch64 byte-pattern assertions gated to
aarch64; W^X expectations now follow the production `host_can_publish_wx`
predicate). On macOS arm64, cross-target clippy for `ae-text`, `ae-raster`, and
`ae-appkit` (`x86_64-unknown-linux-gnu`, `-D warnings`) is clean; the
`ae-shell` cross run is blocked here by the missing `x86_64-linux-gnu-gcc`
for `aws-lc-sys` before lints are reachable. The full native Linux
x86_64 `cargo xtask verify` rerun on the landed revision passed on
2026-12-14 (see Checkout and verification); Linux arm64 native
verification remains open.

Per-tab surface identity and child-frame presentation (2026-12-18, the two
defects the verification owner found in the shell):

- **Generations are scoped by view.** `ae-appkit` keyed its installed layers by
  `SurfaceGeneration` alone, but every host numbers its own view's surfaces from
  1, so the second tab's first bind collided with the first tab's layer
  (`surface generation 1 is already installed`, 0/4 endurance runs at 12 tabs).
  The table is now keyed by `(SurfaceView, SurfaceGeneration)`, where
  `SurfaceView` is the caller's opaque `u64` slot id carried through
  install/reattach/remove/present; the existing generation checks stay. A test
  binds generation 1 from two views, detaches one, and proves the other
  survives. 12 tabs now stay open through the endurance script.
- **Presentation consumes child frames.** `render_and_update_present` rasterized
  the parent shadow and uploaded those bytes, so child frames were validated,
  leased and unused. A present now asks the child for the committed document on
  the live binding (`HostPage`'s committed document plus the surface
  generation), shows those pixels, and falls back to the shadow raster only
  where no child frame answers them yet. The browser stamps every child frame
  with its document, generation and scroll, so a frame that outlived its binding
  is never shown; a scroll-only change asks the child for a scroll round trip
  instead of re-loading the document. Child rasters are device-resolution.
  `DiagnosticsSource` (`child` / `shadow`) rides the trace, and the receipt
  prints `pixels_tab=<n> source=… child_frames_consumed=… child_loads=…
  child_scrolls=… renderer_pid=…` plus totals. Measured with two tabs in one
  window: both tabs present child pixels (0 failures, 2 and 1 frames consumed,
  real renderer pids) and the live replay passes all eight steps with the child
  path active (root and child rasters 2240x1364, 3.03 M and 0.03 M painted
  pixels). Child CPU share over a 12 s scroll/reload window: **2.4 %** with a
  CSS-sized child raster and a host-side upscale, **70.8 %** with the child
  rasterizing at device scale and no upscale loop — the device-scale variant is
  kept because the whole tree costs 2.6 s of CPU against 6.4 s. Focus rings,
  caret and selection are still measured on the shadow raster: that state lives
  on the shadow document until input moves over IPC.
- **Headless sessions keep the shadow path.** Only a window presents child
  pixels, so `progressive_shell`'s commit-latency budgets are unchanged.
- **Open: footprint drift.** The endurance script now finishes (62 commits, 12
  tabs, no stalls, no wrong-view commits) but fails the drift gate at 64 %
  (2.6 GB → 4.5 GB). Each load gets a fresh `ViewId` and the renderer keeps the
  previous `Page` in `self.views` with no destroy message, measured at ≈4 MB of
  child RSS per navigation; reusing a view id would restart its frame sequence
  and be rejected as `ReplayedSequence`. Removing it is a renderer/kernel fix.
- **Tooling.** `tools/compat/ms03/endurance.py` counted commits against the
  frozen `nav_committed` name while reading the shell's own trace kinds, so it
  reported 0 commits on a working shell; it now translates through
  `replay.translate` like every other reader.

Live-window replay (row 5 of the work queue, 2026-12-17): `ae-shell replay
--surface macos --window [--json]` runs the canonical eight-step journey
through the real `AppKit` input path instead of a synthetic copy. Every input
step is a synthesized `NSEvent` (`+mouseEventWithType:location:...`,
`+keyEventWithType:location:...`) posted with `[NSApplication
postEvent:atStart:NO]`, so the existing pump classifies it and dispatches it to
the same window handler real input uses; the renderer-assignment, OOPIF,
`BFCache`, and crash-recovery steps run against the same live session the
window is showing. The receipt and `--json` document carry, per step and in
total, keyboard focus (element, cause, and the UA focus-ring pixels measured in
the focused frame's raster), each click's hit test and its bounds, accessibility
bounds for every node the journey touches cross-checked against
`Embed::accessibility_tree_with_slots`, the isolation, crash-recovery, and
`BFCache` verdicts, startup time, present durations with p50/p99 and
dropped-frame count against `NSScreen.maximumFramesPerSecond`, and process RSS
from `mach_task_basic_info`. A step that does not hold fails the run by name and
exits nonzero. Measured on macOS arm64 (debug build): all eight steps passed,
`synthesized location round-trip offset 0.0,0.0`, click 1 hit `input#search`,
click 2 hit the cross-site `input#widget-input`, pointer focus painted no ring
and all five keyboard stops painted one (688/1056/1600/624/888 pixels), the six
accessibility landmarks matched the `Embed` path to 0.00 px and agreed with hit
testing, process isolation held with a crashed renderer replaced by a fourth
process, the `BFCache` restore preserved the edits, startup was 601 ms, 31
frames presented (p50 71 us, p99 1298 us, 0 of 31 past the 8.3 ms 120 Hz
deadline), and RSS went from 233.6 MB to 296.4 MB (peak 310.0 MB). Honest
limits: the window's root raster does not composite a cross-site child, so
per-frame paint and the focus-ring scan rasterize the owning frame's live
document instead of reading the presented window; wheel input is exercised
through the session rather than a synthesized `NSEvent`; and the gate is an
`#[ignore]`d manual test (`binary_replays_the_journey_in_a_live_window`)
because headless CI has no `WindowServer`. The `ae-appkit` ledger entry moves
from 29 to 37 unsafe blocks (four new single-operation wrappers in the FFI
module plus two `mach` declarations and two `mach_task_basic_info` read blocks),
all with per-block `// SAFETY:` proofs.

## Agent-native engine primitives

[`ae-agent`](../crates/ae-agent/src/lib.rs) (Tier 0 `#![forbid(unsafe_code)]`,
`13/13` tests) and [`ae_embed::sdk::WebView`](../crates/ae-embed/src/sdk.rs)
provide the following features from [SPEC §22](../SPEC.md#22-agent-native-engine-features-ae-agent).

- Generation-stamped `NodeRef` (`g<gen>:n<id>`) handles, budgeted outlines, and
  viewport-partitioned structural diffs (`diff_by_viewport` separating
  `in_viewport` and `out_of_viewport` mutations).
- `read_page()` clean structured extraction of document `<title>`, headings,
  landmarks, tables, hyperlinks, interactive controls, and collapsed visible
  prose, filtering `<script>`/`<style>`/`<template>` metadata and excluding
  style-camouflaged indirect prompt-injection nodes.
- Deep content provenance (`audit_provenance`, `TrustTier`, `HiddenTextReason`,
  and WCAG 2.1 `contrast_ratio_milli`) tagging zero-opacity, micro-font,
  low-contrast camouflage, off-screen, clipped-overflow, zero-area, and
  `aria-hidden` visible mismatches while preserving raw text for explicit audit
  callers.
- Occlusion-aware hit-target verification (`verify_hit_target`) and single-frame
  `AtomicSnapshot` capture with compositor-style Set-of-Mark (`SoM`) RGBA8 1px
  bounding borders and 3×5 numeric badges.
- `WebMCP` tool discovery and JSON Schema argument
  validation (`WebMcpRegistry`) from `<script type="application/webmcp+json">`
  manifests and declarative `data-webmcp-tool` forms.
- Ephemeral Copy-on-Write store forking (`AgentStore::fork_ephemeral`),
  checksummed cold snapshot/restore (`serialize_store_cold` /
  `restore_store_cold`), configurable per-session `ResourceBudget`, and
  bit-identical deterministic session record/replay (`AgentSessionRunner`,
  `SessionRecording`).

Cross-host Linux replay verification and external WebArena/Mind2Web benchmark
runs remain open.

## Other landed slices

These changes are on `main`. Node acceptance remains separate.

- Opacity transitions fire `transitionend` (`TransitionEvent` extends
  `UIEvent`) on the document clock. The display transition machine still uses
  its wall clock. `has_active_transitions` counts connected nodes only.
- A collapsible space before an atomic inline no longer drops that atomic
  from the line. A static mark does not keep the space; a mark trimmed off
  the line end still anchors an absolutely positioned descendant.
- Two-stop non-repeating `linear-gradient()` backgrounds paint on square
  boxes (padding box; premultiplied sRGB, or linear-light when
  `srgb-linear` is explicit). Repeating, radial, conic, rounded boxes, more
  than two stops, and `calc()` stops do not paint.
- The macOS window classifies clicks, printable keys, scroll, and resize.
  DOM click dispatch and visual scroll consumption are still open.
- Positioned boxes paint in DOM tree order. `z-index` other than `auto` is
  not reordered. Floats are not reordered.
- Inline boxes paint their own `background-color`. Selected text uses
  `Highlight` and `HighlightText`.
- [Animation and list-image tests](../crates/ae-shell-headless/tests/list_image.rs)
  cover two-keyframe `element.animate` effects, including `backgroundColor`
  and discrete `listStyleImage`. The latter supports sequence and property-indexed
  keyframes, pause, explicit seeks, cancellation, fill, linear easing and
  computed-style reads. Outside markers support horizontal text, discs,
  squares, color-only `image()` and single-stop linear gradients. Timeline
  playback, stacked effects, URL markers, inside placement and vertical
  writing modes remain open.
- `display` animates discretely across all three timing surfaces. The WAAPI
  effect sampler canonicalizes endpoints and feeds the cascade as an
  animation-origin value (CSS Cascade 5 §6.1), keyframe interpolation applies
  the `none`-preference rule (CSS Display 3 §2.7), and a lazy transition
  machine diffs per-element natural values after each cascade with
  `transition-behavior: allow-discrete` (CSS Transitions 2 §§2–3). Easing
  evaluation implements the CSS Easing 1 §2.3.1 step positions and
  endpoint-tangent cubic Bézier extrapolation. Animation samples participate
  in style sharing identity, so elements with different effects never share
  one computed style.
- Midline floats no longer split the inline formatting context: the inline
  formatter fits once, places the floats the line reaches, and refits against
  their exclusions. Inline-level out-of-flow boxes occupy zero-width logical
  positions and feed static-position marks to absolutely positioned
  descendants. Run-in boxes merge into a following sibling block per CSS
  Display 3 §3.1.
- `text-transform` case mapping (`uppercase`, `lowercase`, `capitalize`)
  applies at shaping time. XHTML documents under the standard public doctypes
  expand the XHTML 1.0 §A.2 named entities without fetching the external DTD,
  and the streaming parser runs parser-inserted classic scripts at their end
  tags. `::part()` forwarding carries context depth through nested shadow
  trees.
- Canvas 2D `getContext("2d", { colorSpace })` (`srgb` and `display-p3` RGBA8 backing stores) with perceptual Oklch gamut-mapped `fillStyle`, `fillRect`, `clearRect`, `getContextAttributes`, `getImageData`, `createImageData`, `putImageData`, and `ImageData`, including canvases reached by `id` on `window`.
- Element ids are copied onto `window` before classic scripts.
- Classic scripts run, then `load`, before the first paint.
- Decorator `addInitializer` order is covered by
  `decorator_add_initializer_timing`.
- `Object.groupBy` uses `ToPropertyKey` and closes the iterator when the key
  conversion is abrupt.
- `Iterator.zip` longest-mode padding stays reachable across a minor GC.
  `test/built-ins/Iterator` tier 0 was 684/684 on `4d6e60eed0`.

## Full Test262 run

The December 14, 2026 run used [Test262 revision `380d42b73e4b`](../corpus-pins.toml).
The loader counted **52,336 cases** after excluding 1,495 staging files and
286 fixtures from 54,117 JavaScript files. Older reports counted 52,341
files at the same revision using a different convention.

```sh
cargo build --release -p ae-testing --bin test262_runner
node tools/ci/provision-corpora.ts --test262-only --corpora-root .corpora --out target/test262-pins.json
target/release/test262_runner --tests .corpora/test262/test --harness .corpora/test262/harness --tier 0 --jobs 10
```

The first run measured
**52,329 passed / 52,336 = 99.9866%** with seven harness errors, all one host
fault (`invalid, freed, or pending-sweep GC pointer`) in
`built-ins/ArrayBuffer/prototype/sliceToImmutable/argument-coercion.js`,
`built-ins/Temporal/Duration/compare/order-of-operations.js`,
`built-ins/TypedArray/prototype/{filter,map}/callbackfn-this.js`,
`built-ins/TypedArray/prototype/map/resizable-buffer.js`,
`intl402/NumberFormat/prototype/format/bound-to-numberformat-instance.js`,
and the async `language/expressions/dynamic-import/await-import-evaluation.js`.
The fixes (a shared `NativeCell` pin in `ae-js-vm` plus rooting across
TypedArray/ArrayBuffer callbacks, the `add`/comparison operators,
`Duration.compare`, Intl `NumberFormat` initialization, and dynamic-import
jobs) raised the same corpus to **52,336 / 52,336 = 100.000%**, zero harness
errors, zero failures, with seven regression tests that fail on the
pre-fix sources under the production 8 MiB nursery.
Ten control cases (an injected wrong-value assertion, an injected throw, a
wrong `negative.type`, and an undefined function, including inside
`module`/`async` flags) all fail with the right verbatim errors, so the pass
rate is not produced by swallowing exceptions.

The full set of 52,336 cases comprised 23,896 built-ins, 23,832 language,
3,405 intl402, 1,086 Annex B and 117 harness cases.

**This is Tier 0 (the interpreter) only.** Tiers 1–3 were not measured over
the full corpus, and no cross-engine oracle was applied, so this is not the
four-tier or oracle headline. The nine-directory CI slice above is 2.5% of
this corpus. Tier 2 still deoptimizes most calls (`call at pc N is not
inlinable`), and Tier 3 is not a substitute for Tier 0.

## Regression policy

- Check color resolution against WPT literals. The earlier implementation
  at `95fb736c20` disagreed with those expectations.
- Do not lower reftest thresholds or widen `wpt-exclusions.toml` to make a
  suite green.
- Do not mark N20 or N21 accepted from a green `cargo xtask verify`.
