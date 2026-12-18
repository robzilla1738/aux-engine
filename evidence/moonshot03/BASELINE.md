# Moonshot 03 baseline (node B)

Recorded 2026-12-17T13:41:07Z by the integrator. This is the starting point every later measurement is keyed to.

## Revision

- BASE (integrated successor of the planning main bf724ff7a): `bf724ff7aee70f3e89383fc40b6f97d4cab926b4` on `main`
- Planning-era main: bf724ff7a; the plan's cited local main fe496b3de is an ancestor of BASE.
- Preview integration branches: all `ahead=0` of BASE, i.e. already merged:
  - preview/compat-lab -> 7aa6eb7b3 (ahead=0)
  - preview/docs-release -> a6238a15f (ahead=0)
  - preview/miri-ae-testing -> b9b563ef3 (ahead=0)
  - preview/miri-layout-cache -> c3e25adfa (ahead=0)
  - preview/render-eng -> 92211bab3 (ahead=0)
  - preview/render-eng-p7 -> ebfa52c4e (ahead=0)
  - preview/runtime-net -> d4b46c2cd (ahead=0)
  - preview/runtime-net-2c -> 73614c9e0 (ahead=0)
  - preview/shell-ui -> 6bcfca25e (ahead=0)
- Live worktrees at baseline: 
  - /Users/robert/.gemini/antigravity/worktrees/d5b9bc2a-7b6c-4f15-92df-b58fdfcae30f/swarm-compat-lab-616f263c  04cd5f05b [swarm-compat-lab-616f263c]
  - /Users/robert/.gemini/antigravity/worktrees/d5b9bc2a-7b6c-4f15-92df-b58fdfcae30f/swarm-render-eng-e87405f3  e47fa48e2 [swarm-render-eng-e87405f3]
  - /Users/robert/.gemini/antigravity/worktrees/d5b9bc2a-7b6c-4f15-92df-b58fdfcae30f/swarm-runtime-net-eb4d5a5a 3ae8754f6 [swarm-runtime-net-eb4d5a5a]
  - /Users/robert/.gemini/antigravity/worktrees/d5b9bc2a-7b6c-4f15-92df-b58fdfcae30f/swarm-shell-ui-164f603c    63f3e5bc8 [swarm-shell-ui-164f603c]
  - /Volumes/1TB/aux-engine/worktrees/compat-lab                                                                7aa6eb7b3 [preview/compat-lab]
  - /Volumes/1TB/aux-engine/worktrees/render-eng                                                                ebfa52c4e [preview/render-eng-p7]
  - /Volumes/1TB/aux-engine/worktrees/runtime-net                                                               d4b46c2cd [preview/runtime-net]
  - /Volumes/1TB/aux-engine/worktrees/runtime-net-2c                                                            73614c9e0 [preview/runtime-net-2c]
  - /Volumes/1TB/aux-engine/worktrees/shell-ui                                                                  6bcfca25e [preview/shell-ui]
- Rune pin: 4c14c01bdb1f54414f6956e2702d1a62677fbc49 (anomalyco/rune, MIT, Copyright (c) 2026 Anomaly)
- Rune commit subject: fix(rune-runtime): isolate PaintKeep and CyclePaint across isolated paint walks (#9211)

## Frozen conditions

- Host: Darwin 27.3.0 arm64, Apple M1 Pro
- Display:           Resolution: 3456 x 2234 Retina
- Engine toolchain: rustc 1.99.0 (b940084d7 2026-09-28) (cargo 1.99.0)
- Rune toolchain file: 1.99.1 (engine pins 1.99.0; conflict recorded for node C/H)
- Corpus pin file sha256: fe34a8883b8f720e9c1caadee3c4a7632ba7d83f178136d398dbe61df31fe363
- wpt corpus revision: 791182be1d23ddd7e5d05b14d07fd53fe6c76c7f
- test262 corpus revision: 380d42b73e4b386bdd4364655ca130b03c3ba735
- Reftest baselines: evidence/reftests/css-color.json evidence/reftests/css-display.json evidence/reftests/css-nesting.json evidence/reftests/css-shadow.json 

## Unreconciled work at baseline

Six parallel lanes were mid-flight when BASE was recorded (CSS colour/run-in/shadow, JIT native coverage, idlharness, AppKit live replay). Their patch set is the list below; BASE is the commit, not the dirty tree.

 M .github/workflows/ci.yml
 M Cargo.lock
 M crates/ae-appkit/src/ffi.rs
 M crates/ae-appkit/src/lib.rs
 M crates/ae-appkit/src/platform.rs
 M crates/ae-dom/src/document.rs
 M crates/ae-dom/src/slots.rs
 M crates/ae-jit/src/lib.rs
 M crates/ae-jit/src/region.rs
 M crates/ae-js-vm/src/exec/jit/deopt.rs
 M crates/ae-js-vm/src/exec/jit/property_cache.rs
 M crates/ae-js-vm/src/exec/subtle_crypto.rs
 M crates/ae-js-vm/src/native.rs
 M crates/ae-raster/src/cpu.rs
 M crates/ae-raster/src/geometry.rs
 M crates/ae-raster/src/gpu.rs
 M crates/ae-runtime/src/dom.rs
 M crates/ae-runtime/src/dom/layout_tree.rs
 M crates/ae-runtime/tests/layout_tree.rs
 M crates/ae-shell/src/interactive/geometry.rs
 M crates/ae-shell/src/interactive/mod.rs
 M crates/ae-shell/src/interactive/replay.rs
 M crates/ae-shell/src/lib.rs
 M crates/ae-shell/src/main.rs
 M crates/ae-shell/src/window_ui.rs
 M crates/ae-shell/tests/cli.rs
 M crates/ae-style/src/element.rs
 M crates/ae-style/src/invalidation.rs
 M crates/ae-style/src/matcher.rs
 M crates/ae-testing/Cargo.toml
 M crates/ae-testing/src/lib.rs
 M crates/ae-testing/src/wpt_dom.rs
 M crates/ae-webidl/src/bind.rs
 M docs/STATUS.md
?? crates/ae-jit/tests/dump_bytecode.rs
?? crates/ae-shell/src/live_replay.rs
?? crates/ae-testing/idlharness/
?? crates/ae-testing/src/bin/wpt_idlharness_runner.rs
?? crates/ae-testing/src/idlharness.rs
?? evidence/moonshot03/
?? tools/ci/test_verify_evidence.py
?? tools/ci/verify-evidence.py

## Baseline conformance (committed, pre-work)

- `evidence/reftests/css-color.json`: 318/321 passed, 2 failed, 0 errors, 1 skipped
- `evidence/reftests/css-display.json`: 224/226 passed, 2 failed, 0 errors, 0 skipped
- `evidence/reftests/css-nesting.json`: 17/17 passed, 0 failed, 0 errors, 0 skipped
- `evidence/reftests/css-shadow.json`: 114/114 passed, 0 failed, 0 errors, 0 skipped

## Reference-host runtime baseline (§B)

Probe: `evidence/moonshot03/reference-probe.sh` drives the AppKit reference host over `evidence/moonshot03/reference-probe.html` (a page animating every 16 ms) and samples per-process CPU of the host and of every child.

```
final_url=file:///tmp/base-probe.html
visible_words=2
scroll_y=0
crashed=false
error_page=false
tabs=1
frames_presented=309
close_reason=timeout
events_handled=0
clicks=0
keys=0
resizes=0
typed_refused=0
navigations=0
navigations_stopped=0
navigation_failure=
scripts_executed=1
script_errors=0
backing_scale=2
results:
t=1 host=34.5 child=0.0 child=0.0
t=2 host=33.3 child=0.0 child=0.0
t=3 host=33.5 child=0.0 child=0.0
frames_presented=309
```

**Finding (pre-P):** two sandboxed `ae-renderer` children exist and answer control messages, but the animated page runs entirely in the trusted host: 33–35% host CPU against 0.0% in both children. A child PID is not evidence of page execution, exactly as the plan states. Startup receipt on a static page: 1 frame, 0 script errors; RSS 232 MB; 259–309 frames presented over a 7 s animated run.

- Cold start to first presented window (debug binary, 3 runs): **2441 / 1496 / 1529 ms**. Above the plan's <150 ms SPEC target; the debug binary is the cause and this is pre-optimisation baseline, not a result.
- Idle page (no animation), 5 one-second samples: host and both children settle at **0.0% CPU** each sample. Idle does not burn CPU today.
- Typing under load: **unmeasured at B** — the reference host has no synthesized-input path yet (the AppKit lane is adding one; see open gates).
