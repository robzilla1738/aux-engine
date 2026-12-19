# Moonshot 03 — running status

Updated by the integrator as milestones land. Governing plan:
[Aux-Moonshot-03-Agent-Handoff](MOONSHOT-03-AGENT-HANDOFF.md) (source of the
node letters B, C, H, U, P, I, N, J, D, S, W, A, Q).

Nothing here is an acceptance decision for a roadmap node.

**Integrated slice: `b3fefcb31`** on `main`, `cargo xtask verify` green on the
same tree (provision, fmt, build, clippy, workspace tests 1,3xx + all suites,
specgen determinism, corpus smokes, parse audits, oracle smoke, fuzz compile,
`cargo-deny`, unsafe-ledger 0 violations, Oxlint 0, WPT exclusions, binding
parity). Earlier integrated slices: `57ff5bd28` / `2b35a9270`.

**Parked 2026-12-18 at the user's request after M1 close-out.** Work is paused
here; the M1 gaps below are the starting list when it resumes. No agent is
running.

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
| Page runs in the assigned child on both hosts | **yes** — the reference host reports `source=child` on every pane and the Rune panes are fed by `frame_request`; the child rasterizes at device scale and carries ~70 % of tree CPU |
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
