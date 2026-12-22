# Agent instructions • Start here

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

Execute **Moonshot 04: Aux Engine to Chrome replacement** on Apple Silicon macOS
as priority 1, with Linux x86-64 and arm64 as required CI gates. Make Aux a
browser a person uses instead of Chrome, then beat Chrome on conformance, speed,
memory and security. [SPEC.md](../SPEC.md) is binding and its north-star targets
are the finish line.

This handoff was written at the start of Moonshot 04 because no
`docs/MOONSHOT-04-AGENT-HANDOFF.md` existed in the baseline tree. It captures the
objective, the invariant rules, the measured starting point and the active
ownership map. It does not replace SPEC.md or the roadmap.

## Baseline

- Local `main` baseline SHA: `c9ea729c5095e3a9e58a805a8b34b57212eaaa94`
  ("Resumed wave: WPT DOM, Test262, CSS, a11y, wasm, net, media, storage, Rune host").
- Baseline recorded 2026-12-20 before Moonshot 04 edits.
- Toolchain pinned by `rust-toolchain.toml`: Rust 1.99.0.
- Corpora: `.corpora/wpt`, `.corpora/test262`, `.corpora/webref`,
  `.corpora/html5lib-tests`, `.corpora/wasm-spec` pinned by `corpus-pins.toml`.
- Baseline verification receipt: [`evidence/moonshot04/BASELINE.md`](../evidence/moonshot04/BASELINE.md).

## Non-negotiable rules

1. **Whole-corpus denominators.** Report against all of WPT, all of Test262 and
   the whole site corpus. A test that cannot run is a failure. Never change an
   exclusion, tolerance, timeout or budget to move a number.
2. **Real path or it does not count.** Done means the sandboxed renderer runs it
   for a live page in the shipping host.
3. **`main` is always green.** Full `cargo xtask verify` and green CI on macOS
   arm64, Linux x86-64 and Linux arm64 for every commit. One purpose per commit.
   A gate that could not run on a platform is reported as unmeasured, not green.
4. **Fix root causes in the engine.** No site hacks, no stubs, no silent
   fallbacks. Every fix adds the test that guards it.
5. **Maximum capability, zero nerfs.** Guard untrusted web content at process,
   capability and parser boundaries; never restrict the user or embedder.
6. **Tiered memory safety.** All crates start Tier 0 (`#![forbid(unsafe_code)]`).
   `unsafe` is allowed only in ledgered Tier 1/2 crates with `// SAFETY:` proofs.
   The unsafe-ledger budget only ratchets down unless explicitly reviewed.
7. **Spec traceability.** Standards algorithms cite the exact spec section in
   doc comments.
8. **No pushing** unless the user explicitly requests it.

## Dogfood ladder (sets priority)

- **L1** Read the web at native scroll smoothness.
- **L2** Logged-in apps: GitHub, Gmail, Slack, Notion, banking, checkout.
- **L3** Media and calls: YouTube, Netflix, Meet, Zoom.
- **L4** Heavy apps: Google Docs, Figma, VS Code Web, Maps, WebGPU.
- **L5** Default browser for 30 days with zero fallbacks.
- **L6** Ahead of Chrome on WPT, Speedometer, JetStream, MotionMark, memory,
  energy.

## Tracks (parallel; each gate reproduced by a second agent)

| Track | Mission | Gate |
| --- | --- | --- |
| **G Ground truth, first** | Green CI. Full WPT with wptserve and testdriver beside Chrome, Firefox, Safari. Test262 with every JIT tier forced. 10,000-site corpus, 300 app journeys. Pinned perf lab. STATUS generated from CI. | Ranked failures are the work queue; no gate claimed without an exact receipt. |
| **K Process and security** | Shadow document call sites 37 → 0. Renderer-per-site, network, GPU, storage, utility processes. OOPIFs. Linux sandbox equal to Seatbelt. Fix `ae-ipc` shared memory on Linux. IPC fuzzing. | Strict isolation with no shadow execution bypass; negative tests fail closed. |
| **N Networking** | Streaming everywhere. Own HTTP/1.1, 2, 3. HTTP and code caches. Cookies, CORS, CSP, COOP, COEP. Preload scanner, bfcache. | Beat Chrome LCP. |
| **J JS and Wasm speed** | Inline caches, OSR, all four tiers on every language feature. Concurrent generational GC under 1 ms pauses. Arm64 and x86-64 on real hardware. | Test262 99.8% all tiers; beat Chrome on JetStream and Speedometer. |
| **R Rendering** | All of WPT `css/`. Incremental, parallel style and layout. GPU raster and compositor thread, zero dropped frames at 120 Hz. Fonts, SVG, Canvas, WebGL, WebGPU. | Beat Chrome on MotionMark. |
| **W Web APIs** | Every interface generated from webref IDL. Forms, editing, IME, clipboard, input, device APIs, WebAuthn. | 100% Interop and Baseline. |
| **S Storage and workers** | IndexedDB, Cache, OPFS, service and shared workers, installable apps. | Gmail and Docs work offline and survive a kill. |
| **M Media** | Sandboxed codecs with hardware decode, MSE, EME, Web Audio, WebCodecs, full WebRTC. | L3. |
| **B Browser product** | Tabs, profiles, passwords, passkeys, Chrome import, unrestricted MV2/MV3 extensions, DevTools parity, auto-update, fast security patches. | L5. |
| **A Accessibility** | Platform trees, real screen-reader suites. | Real AT task coverage. |
| **P Platforms** | macOS and Linux equal first; then Windows, Android, iOS. | Same gates on each target. |
| **X Assurance** | Continuous fuzzing, unsafe ledger only ratchets down, proofs in CI, red team. | No regressions; evidence reproducible. |
| **Y Agent-native** | Meet SPEC agent targets across isolated frames. | Agent latency and determinism gates. |

## Order and current gates

G gates everything. K before B. N and K before M. J and R start now and never
stop. A, X, Y block every rung.

Current honest position at baseline: Aux Engine is an experimental engine, not a
daily driver. Tier 0 Test262 is 52,336/52,336 runnable cases; the current-spec
Wasm core is 65,492/65,492 plus 459/459 threads assertions; four committed CSS
reftest ratchets hold 677/678 recursive pairs (one upstream `rel=mismatch` skip);
WPT DOM slices and static accessibility assertions pass their recorded
denominators. Full WPT (all directories), full Test262 across all four tiers,
the 10,000-site corpus, the 300 app journeys, Linux arm64, and the pinned perf
lab are not yet closed. See [STATUS.md](STATUS.md) and
[MOONSHOT-04-STATUS.md](MOONSHOT-04-STATUS.md) for current receipts.

## Swarm ownership and integration

- One integrator owns `main`, shared manifests, `docs/`, `evidence/` dashboard
  files, and final verification. Workers own disjoint crates and work in
  isolated git worktrees under `worktrees/m04-*` on branches `m04/*`.
- Wave 1 lanes at baseline `c9ea729c5`:
  - `m04/idl` — WPT WebIDL/DOM conformance in `ae-js-vm`, `ae-dom`,
    `ae-runtime`, `ae-webidl`, `ae-testing`.
  - `m04/css` — CSS layout fidelity, starting with `shape-outside` /
    `shape-margin` in `ae-css`, `ae-style`, `ae-layout`, `ae-text`,
    `ae-render-tree`, `ae-paint`, `ae-raster`, `ae-compositor`.
  - `m04/net` — SPEC §6/§7 networking, security-policy and parser conformance in
    `ae-net`, `ae-url`, `ae-encoding`, `ae-html`, `ae-xml`, `ae-xslt`.
  - `m04/host` — process-boundary and shadow-call elimination in `ae-shell`,
    `ae-renderer`, `ae-kernel`, `ae-ipc*`, `ae-embed*`, `ae-appkit`,
    `apps/aux-rune`.
- Workers commit one purpose per commit, add a guarding test per fix, run
  focused tests/Clippy/fmt, and report exact commands, before/after counts and
  open gaps. The integrator cherry-picks or merges one commit at a time and
  runs full `cargo xtask verify` on `main`; each gate is reproduced by a second
  agent before it is reported as met.
- After each milestone the integrator updates the dashboard and reports: SHA,
  what Robert can now do, dashboard deltas, failed or unmeasured gates, and next
  assignments. Never report an unrun gate as met.
