# Moonshot 03 — running status

Updated by the integrator as milestones land. Governing plan:
[Aux-Moonshot-03-Agent-Handoff](MOONSHOT-03-AGENT-HANDOFF.md) (source of the
node letters B, C, H, U, P, I, N, J, D, S, W, A, Q).

Nothing here is an acceptance decision for a roadmap node.

**Integrated slice: `57ff5bd28`** on `main`, `cargo xtask verify` green
(provision, fmt, build, clippy, workspace tests, specgen determinism, corpus
smokes, parse audits, oracle smoke, fuzz compile, `cargo-deny`,
unsafe-ledger 0 violations, Oxlint 0, binding parity). Everything below is in
that commit unless marked open.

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

It still does **not** establish presented-pixel pacing: the window raster does
not composite a cross-site child, so paint counts come from the live document
and `frames_presented` stays an upload count. Details and limits:
[`live-window-replay.md`](../evidence/moonshot03/live-window-replay.md).

## Rune controls (`U`, first tranche)

`apps/aux-rune` now holds real `Host` views, one per pane with an explicit
binding generation invalidated before reuse; tabs, back/forward/reload/stop and
recovery derive from host events only. Pending typed text is kept apart from the
committed origin, which comes from `nav.committed` alone and is restored on
failure. Four live runs at 415/415 checks: background detach with the document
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

## Open gates

| Gate | State | Owner |
| --- | --- | --- |
| Reference host wired to the contract | in progress; `ae-shell` does not compile yet | host wiring |
| Page execution inside the assigned child | transport landed in `ae-ipc*`/`ae-kernel`/`ae-renderer`; not yet presenting child frames | P |
| ≥99 % on-time 60 Hz | **0.14 %** (scroll) and **0.0 %** (caret); re-measured unchanged while expected frames rose ~8 % | D |
| ≤50 ms input-to-visible | **86.3 ms** UI p95 (7/30 trials ≤ 50 ms), regressed from 34.1 ms; page p50 15.8 / p95 64.3 ms. The pump's child round trip is synchronous on the UI thread | P, D |
| Four negative detectors (frozen page, stale frame, ignored input, duplicate commit) | 4 of 5 still red; `early_exit` passes and bites under a forced `SIGKILL` | P |
| `frames_presented` is an upload count, not scanout | measured; no scanout confirmation exists | D + P |
| The window draws the parent shadow, never the child's chunks | child chunks are validated and leased but unused; child CPU stays 0.0 % | shell |
| Per-tab surface generations collide | each tab numbers surfaces from 1 and the layer table keys by generation alone: 0/4 endurance runs at 12 tabs, 6/6 with one tab | shell |
| Endurance (12 tabs, 1 h, ≥100 ops, 10 % drift) | scaffold written, cannot pass until the surface collision is fixed | Q + shell |
| VoiceOver, fullscreen, cross-window tab move, IME on the Rune host | unmeasured | H → U |
| `ae-appkit` unsafe budget | 29 recorded, 37 already used before this work; needs an approved re-baseline | integrator |
| Rune-hosted browser controls (`U`) | tranche 1 and 2 done: 432/432 checks over four runs, pixels from `frame_request`, a11y subtree once per commit, typed recovery; VoiceOver/IME/fullscreen/cross-window still unmeasured | U |
| `html/dom/idlharness` | ends in an `ae-js-vm` GC `HostError` | J |
| XHTML `<style>` keeps its `<![CDATA[` markers | whole sheet dropped instead of one rule; affects `t31` mismatch work | N04 owner |

## What Robert can test now

```
bash evidence/moonshot03/reference-probe.sh          # the idle-child finding
cd apps/aux-rune && cargo run --release               # Rune window, diagnostic view
python3 bindings/check.py                            # ABI 2 / contract 1 parity
```

## Next assignments

U (browser controls on the H adapter) can start. P continues extraction and
must produce the six proofs before M1. Q finishes the trace keys and the slot
lock. The integrator re-baselines the appkit ledger, lands the reference-host
wiring and commits the first integrated slice.
