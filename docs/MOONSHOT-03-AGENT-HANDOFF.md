# Agent instructions • Start here

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

Execute the Moonshot 03 roadmap below for Aux Engine on Apple Silicon Mac. Implement the work. Use Rune for the browser application and controls, with Aux Engine owning every web page. Preserve the existing Preview as an independent reference host. No distribution, DMGs, releases, Linux work or visual shortcuts.

Start by reading the repo instructions, SPEC.md and current evidence. Reconcile the latest integrated main and active work. Record the exact baseline first. Preserve local changes and existing profiles. Reuse working code and prove which components are on the real execution path.

Use one integrator and up to three isolated workers. The integrator owns the SDK and shared wiring. Start Rune native hosting, renderer process tracing and independent Mac qualification in parallel. Freeze the versioned contracts before implementing the cross-process path. Keep one writer per shared file and one exclusive performance measurement slot. Use the roadmap below for pinned sources, dependencies, tests and thresholds.

The first demonstration is a Rune Mac window displaying two live sites through Aux. Prove JavaScript and page rendering execute in their assigned sandboxed children. Pause one test-owned renderer. Type into the address bar and interact with the second site. Recover the failed tab without restarting the browser. Prove the same engine path from the AppKit reference host. Include PIDs, frame provenance, a recording and a regression test. A UI mockup, idle renderer process or screenshot comparison cannot establish this milestone.

Continue through isolation, scheduling, graphics, runtime, networking, storage, workers, web applications and advanced workloads. Do not stop at the first demo. Preserve agent and accessibility capabilities. Keep the engine independent of Rune. If a Rune integration fails its gate, record the precise blocker, evaluate the alternate hosting topology in the plan and continue independent engine work.

After each integrated milestone report the SHA, what I can test, the evidence, failed or unmeasured gates and the next assignments. Keep original targets visible. Never improve scores by suppressing errors, skipping scripts, hiding frames or changing the denominator. No release work.

---

# Moonshot 03 • Rune on Mac and the Aux engine architecture

**Agent execution roadmap • 17 December 2026 • Apple Silicon macOS only**

## What Robert should be able to do first

Open a Rune window, navigate a real Aux page, type in the address bar while that page is busy, open another site in a second tab, and keep using it when the first renderer exits. Recover the first tab without restarting the window. Show which process ran JavaScript, which produced the page frame and which presented it. Demonstrate the same engine from the existing Preview without Rune.

That is the first integration milestone, **M1**. It is deliberately smaller than full site isolation. Follow it with **M2**, a resilient everyday Mac browser, then **M3**, a production-quality rendering and runtime foundation. The phases below are acceptance points. Independent work can start sooner.

**Scope.** Build the browser interface on Rune wherever the integration passes its tests. Keep Aux Engine standalone, clean-room and usable by other hosts. Keep the existing AppKit Preview as a comparison host. No DMGs, installer work, distribution, tags, published releases or Linux work. Use local development binaries. Preserve installed Aux, existing user profiles and unrelated work. Follow repository AGENTS.md, SPEC.md, docs/STATUS.md and docs/ROADMAP-EXECUTION-GRAPH.md on the execution revision. Do not silently change existing acceptance gates.

## Starting line and priorities

GitHub main at planning time is [bf724ff7a](https://github.com/robzilla1738/aux-engine/tree/bf724ff7a). The last measured engine is 63f3e5bc8. Local main at planning time is fe496b3de, 27 commits behind. Reconcile this at execution, including concurrent agent work. GitHub source inspection establishes feasibility hypotheses. No Rune integration or benchmark is claimed here.

| Evidence | What it establishes | What remains open |
|---|---|---|
| [Moonshot 02 results](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/docs/MOONSHOT-02-REPORT.md) | One strict Mac run passed 74/100, including 16/20 priority. 15 failed and 11 were externally blocked. No crashes or timeouts. | Only 60/100 passed the native task and looked recognizable on desktop. React and Notion froze. The second full run, latency trials and one-hour soak were deferred. |
| [CPU qualification](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/docs/CPU-MOONSHOT-REPORT.md) | On 714cf8c91 the settled Aux homepage measured 0.015% median tree CPU. The moving fixture measured 7.21%. | Repeat on the integrated engine and both hosts. Prove motion, timing and energy separately. |
| [Renderer entry](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/crates/ae-renderer/src/main.rs) and [shell](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/crates/ae-shell/src/interactive/mod.rs) | Child sandbox and site locking exist. The child currently handles control messages. FrameRuntime in the shell owns a live WebView. | Move actual untrusted document work behind the process boundary. A child PID is insufficient evidence. |
| [SDK](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/crates/ae-embed/src/sdk.rs) and [tick implementation](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/crates/ae-embed/src/lib.rs) | HostSurface::MacOS stores a layer ID. WebView contains Embed. Task and evaluation budgets are 250 ms and 8 s. | Prove attachment, teardown, cancellation and bounded responsiveness. Budget ceilings are not measured latencies. |
| [AppKit](https://github.com/robzilla1738/aux-engine/blob/bf724ff7a/crates/ae-appkit/src/platform.rs) | Existing CPU-backed CGImage and partial presentation provide a useful reference. | Trace actual copies and GPU synchronization. Borrowed Rust frame data alone does not establish end-to-end zero-copy. |

**Priority rule.** Fund the process boundary, nonblocking host API and Mac surface contract before expanding chrome. Fix underlying platform behavior even where a screenshot already passes. A score gain cannot close an architecture requirement.

## The Rune decision

Pin [anomalyco/rune at 4c14c01bdb1f54414f6956e2702d1a62677fbc49](https://github.com/anomalyco/rune/tree/4c14c01bdb1f54414f6956e2702d1a62677fbc49) for the first experiment. It is pre-release. Inspect its [feature manifest](https://github.com/anomalyco/rune/blob/4c14c01bdb1f54414f6956e2702d1a62677fbc49/crates/rune/Cargo.toml), [native view contract](https://github.com/anomalyco/rune/blob/4c14c01bdb1f54414f6956e2702d1a62677fbc49/crates/rune/src/native_view/mod.rs) and [Mac implementation](https://github.com/anomalyco/rune/blob/4c14c01bdb1f54414f6956e2702d1a62677fbc49/crates/rune/src/native_view/macos/mod.rs). Verify compiler compatibility, license obligations, audited dependencies, build size and feature closure. Start with a supported build, then measure a reduced Mac feature set retaining Metal, accessibility, menus, text editing and required native hosting. Lock the revision. Keep updates reviewable and rerun hosting tests on each change.

| Owner | Responsibility |
|---|---|
| Rune application | Window lifecycle, tabs, address/search field, history suggestions, sidebar, commands, settings, permission and download surfaces, find bar, crash recovery UI, agent and inspector panels. |
| Mac host adapter | NSView attachment, scale/geometry, responder handoff, accessibility boundary, presentation lifetime and native services. Hide all Rune-specific code on the application side. |
| ae-embed | Stable host-facing engine, partition, view, navigation, delegate, input, surface, accessibility and agent contracts. |
| Aux engine | Web semantics, DOM, JS, layout, input dispatch inside content, page typography, display lists, scheduling, isolation, network policy, storage, media and web GPU workloads. |

**Preferred implementation.** Create an isolated application workspace at proposed path apps/aux-rune/ with its own lockfile, outside the engine Cargo workspace dependency graph. Follow actual workspace discovery rules. Only the application depends on Rune. Its only Aux engine entry point is ae-embed. No dependency on ae-shell or its internals. Keep framework GPU, text and layout dependencies out of engine crates. Use cargo tree and an automated dependency-boundary check in both directions. Keep the engine buildable offline under its existing dependency policy.

Use Rune's Rust API directly. Store a stable NativeView slot in the pane state and mount it with El::native_view. On the main thread, acquire the documented window handle and attach an Aux-owned child NSView to Rune's container. Rune owns its container. Aux owns the content view and its layer. Keep one slot per visible pane with an explicit binding to a logical view. Detach a background tab without destroying its document. Invalidate the old binding before reuse. Do not recreate the native view on every UI update.

Use one AppKit event loop. Never nest the Preview pump inside Rune. Keep platform-specific unsafe operations in already permitted, audited boundaries with safety proofs and no unauthorized ledger increase. Expose a safe attachment guard through ae-embed. A numeric ID is an opaque lookup key, never an address or a transferable pointer. No native UI object crosses a process.

**Real integration hazards.** Native children sit above Rune's Metal canvas. Verify the pinned version's overlay cutouts, modal hiding, hit testing and responder handoff. Exercise omnibox suggestions, context menus, permission sheets, tooltips, fullscreen, moving a tab between windows and VoiceOver. A hidden or covered page must neither receive clicks nor retain unintended keyboard focus. Never allow page pixels to occupy trusted origin or permission UI. For menus that cannot be correctly occluded, use an appropriate native panel or fix the hosting contract.

**Decision after the experiment.** Prefer NativeView when it passes. If a measured host limitation remains, compare an AppKit-owned window with Rune chrome hosted via its native LayerHost and a sibling Aux surface. Verify the exact API at the pin. [rune-embed](https://github.com/anomalyco/rune/blob/4c14c01bdb1f54414f6956e2702d1a62677fbc49/crates/rune-embed/src/lib.rs) drives Rune element trees from external runtimes. It is unnecessary for the preferred Rust host. If neither route meets focus, accessibility, power and presentation gates, retain the reference host and document the precise upstream blocker. Continue the engine work. Never translate the web DOM to Rune elements, use a hidden system webview, or stream page screenshots through Rune.

## Target system and interfaces

~~~text
Rune Mac host                 AppKit reference host            Headless client
      └──────────────────────────────┼──────────────────────────────┘
                       ae-embed public interface
                    engine handles + event delivery
                                   │
            trusted kernel • routing • permissions • lifecycle
              ┌────────────────────┼────────────────────┐
       network / storage     site-bound renderers    agent / diagnostics
        policy + data         DOM, JS, layout          authorized views
                                    │
                          retained paint updates
                                    ↓
                 compositor / isolated graphics service
                     Aux Metal → leased IOSurface
                                    ↓
                  host-owned native presentation layer
~~~

This is a target architecture. Prove each boundary separately. An early isolated CPU renderer may produce validated shared-memory damage buffers before the graphics service exists. Keep it as a correctness reference with measured costs. No untrusted page execution in the trusted host in the new path.

**Proposed contracts to ratify in C.** Extend the existing §21 SDK. The names below specify behavior and are proposals, not calls known to exist.

| Contract | Required behavior and test |
|---|---|
| Engine → Partition → View | Stable handles with generation numbers. One owner for each mutable document. Destroying or replacing a view revokes pending work. Normal and ephemeral storage stay separate. |
| Command → Event | Nonblocking requests return IDs. Navigation emits started, redirected as needed, committed and exactly one terminal outcome. Distinguish same-document changes. Reject stale completions after Back, replacement, close and renderer restart. |
| Surface binding | Bind, resize, suspend, reattach and detach. Carry device scale, viewport in points, pixel extent, color space, visibility and generation. Retire resources only after the last consumer releases them. Make late frames harmless. |
| Frame delivery | Include document and surface generation, frame sequence, damage, resource lease and completion signal. Validate dimensions, formats, strides, regions and ownership. Bound in-flight work. Coalesce only replaceable updates while preserving accumulated damage. |
| Input and delegates | Explicit ownership for commands, pointer capture, IME marked text, selection, shortcuts, prompts and downloads. Include trusted origin, frame, gesture context and cancellation. No synchronous IPC waits or reentrant mutable app calls on the UI thread. |
| Diagnostics | Correlate view, site, renderer PID, navigation, task, layout, frame and presentation with monotonic timestamps. Redact sensitive payloads. Count errors, cancellations, deadline exits, dropped messages, frame misses and copies separately. |

## Dependency graph

Solid arrows supply required inputs. Dotted arrows are acceptance dependencies. Q can build measurement tools from B. Shared files and the timing machine are scheduled separately.

```mermaid
flowchart LR
 B[Baseline] --> C[Contracts]
 B --> H[Rune host experiment]
 B --> Q[Independent qualification]
 C --> P[Real child renderer]
 C --> U[Rune browser controls]
 H --> U
 P --> M1[Two live sites in Rune]
 U --> M1
 Q -.-> M1
 P --> I[Isolation and recovery]
 C --> N[Resource loading]
 C --> J[Event loop and JS]
 C --> D[Rendering and GPU]
 C --> S[Storage and workers]
 N --> W[Modern applications]
 J --> W
 S --> W
 M1 --> M2[Everyday Mac workflows]
 I -.-> M2
 W -.-> M2
 D -.-> M2
 Q -.-> M2
 D --> A[Advanced graphics and media]
 J --> A
 M2 --> M3[Integrated engine proof]
 A -.-> M3
 Q -.-> M3
```

**What determines elapsed time.** The most uncertain path runs through C → P → I, then cross-process frames, users' input and graphics recovery. H can disprove a host choice early. Do not postpone P for chrome work or block CPU-based M1 on Metal. Start JS, storage and network work against versioned contracts as capacity frees. Re-estimate after the first trace and surface teardown test.

## Outcome registry and test contracts

All implementation nodes are planned. B is the first action. Each owner returns a change reference, focused tests, measured evidence, integration request and remaining risks. Record verified versus accepted separately.

### B • Integrator • exact starting point

Fetch and inspect current heads, active worktrees, local changes and outstanding agent branches. Preserve work, identify the integrated successor of bf724ff7a, record its full SHA as BASE and record the Rune pin. Freeze compiler, SDK, profile, corpus, scoring, display and thermal conditions. Reproduce the reference app in an isolated profile. Capture startup, typing under load, idle CPU, page frame ownership and process IDs. Use the historical results above only for context. Freeze one trace format and an evidence index keyed by revision.

### C • SDK owner • a host never needs a document reference

Own ae-embed, its navigation and SDK modules, plus compatibility with ae-embed-ffi. Define the six contracts above, including thread affinity and failure semantics. Keep a migration path for existing clients. Move page operations needed by the new host behind the API. No direct access to Embed, WebView internals, RefCell<Document> or shell globals from Rune. Test from a separate consumer with engine internals unavailable. Reject stale frame and navigation IDs in tests. Deliver a compilable example and contract version.

### H and U • Rune owner • first native surface, then browser controls

H begins with a native diagnostic view containing moving test geometry. Demonstrate 100 attach, resize, hide, restore and detach cycles. Check lifetime, overlay, focus and backing scale at fractional zoom. Use Rune headless tests for chrome state and live AppKit checks for actual native behavior. Record the host decision. A synthetic view only qualifies H.

U replaces the diagnostic view with the SDK binding. Build tabs, editable address field with committed-origin display, commands, Back/Forward, loading, stop, reload and recovery first. Derive UI state from view events. Keep pending typed text separate from the committed origin. Next add find, history, preferences, tab detachment, split panes with independent focus, profile selection and delegate-driven prompts. Run command routing, input methods, text selection, clipboard, full keyboard access, VoiceOver and mixed-DPI checks. Use native accessibility for chrome and connect the page's semantic subtree exactly once. Keep the GPU idle when neither chrome nor content changes.

### P • Renderer owner • prove the page runs in the child

Extend ae-ipc-schema, ae-ipc, ae-kernel and ae-renderer with a negotiated protocol, bounded queues, cancellation and explicit shutdown. Use the existing site lock and sandbox. Extract page execution from ae-shell into engine-owned code shared with the renderer. The renderer owns parsing, DOM, JS, style, layout and paint generation. Start with deterministic HTML via a broker, then two distinct live sites. Use the existing trusted network client behind a minimal broker for M1. If that path cannot enforce the required policy, pull the necessary part of N forward before live testing. Never grant ambient network or filesystem access for convenience.

Deliver a trace proving a script changed the DOM and produced a frame in the assigned child. Suspend a disposable test renderer while typing into the Rune omnibox and scrolling another tab. Terminate only the test-owned child, verify a single crash notification, restore by fresh navigation and reject all prior frames. Check a changed protocol version fails cleanly. Run the same sequence with the reference host.

**M1 exit** — Both hosts display the same controlled page using the isolated path. Two sites have independently verifiable process identities. One blocked or failed page leaves the other page and chrome responsive. Navigation, keyboard, focus, error recovery, visible motion and 100 attachment cycles pass. Provide a short Mac recording plus a process and frame trace. Keep any unfinished legacy path visibly identified in diagnostic output.

### I • Kernel owner • isolation and lifecycle at real browsing scale

Implement site assignment across redirects, subframes, opener relationships and process swaps. Distinguish origin, site and storage partition. Coordinate out-of-process iframes, scrolling, focus, accessibility, postMessage, history, page freeze and restoration. Validate sender authority and revoke capabilities on navigation or crash. Exercise same-site cross-origin frames, cross-site nesting, private windows, permission cancellation and a failed subframe. Prove no stale cross-tab frame, grant, cookie or input delivery. Track process memory, spare startup and priority under pressure.

### N • Networking owner • one resource lifecycle

Consolidate shell preloads, headless requests, fetch, script/module loading and dynamic resources behind shared request semantics. Preserve parser blocking, async/defer ordering, import maps, redirects, cookies, CSP, CORS, cache validation, origin policy, streaming, backpressure and cancellation. Make priority visible in traces. Prove a slow stylesheet, delayed font, redirect and canceled module request do not create duplicates or late commits. A navigation or service-worker response must obey the same policy as its ordinary request. Test on controlled HTTP origins before live websites.

### J • Runtime owner • reliable execution while the user interacts

Trace the existing 250 ms task budget, 8 s evaluation ceiling and shell's 20 s fallback window. Identify stalls and dropped work before changing deadlines. Ensure waits never block the host. Preserve JS run-to-completion, microtask checkpoints, observers, custom elements, module evaluation and animation ordering. Account for deadline exits and unhandled failures explicitly. Verify a responsive omnibox does not conceal a frozen page. Compare callback ordering and end states to targeted WPT cases.

Measure executed code by compiler tier, interpreter fallback reasons, allocation rate and GC pause distributions. Prioritize high-frequency interpreter fallbacks, inline caches, deoptimization state and moving-GC root correctness. Compare identical work across tiers including deoptimization and collection during callbacks. Never treat the prior interpreter Test262 count as optimizing compiler coverage. Publish eligible, executed, skipped and failing cases by tier. Preserve interpreter-only operation.

### D • Rendering owner • retained page work through actual display

Instrument style invalidation, layout fragments, paint reuse, glyph and image cache hits, raster tiles, bytes copied, queue depth, GPU completion and actual display time. Use targeted changes to prove bounded work on large documents. Reuse shared fragment geometry for hit tests, accessibility and paint. Test transformed and sticky elements, clipping, variable fonts, canvas, zoom, nested scroll and delayed assets. Compare deterministic incremental frames to forced full CPU renders at identical timestamps.

Feed retained display lists and property updates to the Aux compositor. Drive eligible scrolling and animations off the page thread. Bring up the owned Metal backend through ae-gpu and ae-shader with explicit graphics isolation, surface leases, synchronization, device-loss recovery and bounded caches. Test CPU reference and GPU output independently. No CPU readback or full-window uploads on the normal accelerated unchanged-frame path. Keep a measured CPU reference path. Validate layer composition and color correctness on Retina displays. Rune renders only its chrome. Do not share device objects across frameworks without evidence that a public contract and measurable benefit exist.

### S • Platform owner • persistent applications

Trace existing ae-storage, ae-storage-kv and ae-workers capabilities from real page entry points. Complete partitioned cookies, storage events, durable IndexedDB transactions, quota, cache storage, dedicated and shared workers, service worker registration, update, fetch interception and structured cloning in that order where dependencies require. Make background activity observable. Demonstrate a controlled offline app reopening after process restart, an interrupted transaction recovering atomically, a worker surviving the correct lifecycle and an ephemeral profile leaving no persisted site state. Verify memory pressure and eviction. Coordinate request interception with N and identity with I.

### W • Web platform owner • workflows with verifiable effects

Reduce the earliest divergence in each failed journey to a standards test. Pair assigned owners across J, N, S and D. Focus first on frozen React and Notion page transitions, YouTube search hydration and Reddit content classification. Then examine OpenAI and Figma, where earlier navigation success coexisted with poor visual fidelity. Treat sites as probes, never conditions in engine code. Keep blocked live sites blocked and use controlled equivalents for development.

Exercise editable text, composition, drag selection, forms, SPA navigation, Back with scroll restoration, file pickers, permission decisions and network recovery. For each action verify the actual target, observable state change and presentation. Track scripts fetched, executed, aborted, deferred and failed. A smaller error count with less code executed is inconclusive.

### A • Graphics, media and tooling owners • advanced workloads

Split only after API contracts stabilize. A1 covers Wasm modules, memory growth, JS interop and compilation behavior. A2 covers isolated decoding, hardware acceleration, A/V sync, streaming, audio focus, seek and suspend. A3 covers canvas, WebGL and WebGPU through Aux-owned validation and rendering paths. Test device recovery and resource cleanup. Each owner must show a page invoking the implementation, the producing process and a visible or audible result. Preserve existing SPEC gates for extensions, PDF, WebRTC, WebNN and other platform work. This milestone does not certify them.

In parallel with M2, use Rune for the **operator interface** to ae-devtools and ae-agent. Show per-tab process identity, CPU, memory, last presented frame, request waterfall, long tasks and invalidation causes. Use semantic snapshots with origin, frame and revision provenance. Allow authorized agent actions through the same SDK as other hosts. Reject stale targets. Test action cancellation, focus and isolation. Preserve clean-room DevTools ownership. Do not couple the engine to Rune or grant a web page privileged agent commands.

## Integration and acceptance

**Q • Independent verification owner.** Start from B. Use existing tools/compat, evidence/perf/preview-cpu and evidence/perf/moonshot02-qual. Keep v3-strict frozen and record a separate stronger result when adding assertions. Require negative tests for frozen pages, earlier-than-expected exits, stale frames, ignored input and duplicate commits. Verify current harness behavior before trusting it. For every result record commit, lockfile, profile, app identity, Mac hardware, refresh, power, corpus and timestamps. Compare the old reference build, the updated reference host and Rune on the same engine. This separates engine changes from Rune overhead.

| Required proof | M2 gate | M3 engineering target |
|---|---|---|
| Architecture | Isolated page execution by default in both Mac hosts. All renderer, site swap, iframe, storage and recovery tests pass. | No legacy in-process execution in the shipping-intent Mac path. Independent headless client exercises the same public contract. |
| Native browsing | ≥85/100 strict and ≥18/20 priority on each of two independent runs. | ≥90/100 and ≥19/20. Keep external blocks in the denominator. |
| Visual and functional overlap | Preserve ≥85/100 recognizable both widths and ≥16/20 Strong priority as Moonshot 02 targets. Publish overlap with native successes. | ≥85/100 pass the native task and are recognizable at both widths on the same SHA. |
| Input and load | p95 input-to-visible ≤50 ms, including background page load. Controlled meaningful paint p95 ≤1 s warm and ≤2 s cold. | Maintain under multi-tab contention. Reachable priority pages p75 ≤2.5 s warm and ≤4 s cold. |
| Display | ≥99% on-time 60 Hz scroll frames. Record presented frames, not submitted frames. | Retain SPEC zero-drop 120 Hz scroll target on actual supported hardware. Synthetic results cannot close it. |
| CPU and energy | ≤1% settled tree CPU, ≤0.5% hidden without required work, ≤10% moving Aux fixture and ≥90% improvement over reproducible original high baseline. | Preserve across both hosts. Compare actual GPU load, energy, wakeups, CPU and memory together. Flag any shift of work outside sampled processes. |
| Endurance | 12 tabs, one hour, ≥100 mixed operations, zero unexpected crashes or stalls, no wrong-view commits. Last warmed ten-minute median footprint within 10% of first comparable interval. | Repeat with renderer and graphics recovery in separate controlled trials. Track leaked surfaces, workers and outstanding requests after close. |

These are goals. Pending and unmeasured gates stay open. A successful benchmark cannot compensate for a failed isolation, correctness or user interaction gate. Run the CPU baseline protocol of 15 s warmup plus three alternating 60 s trials per condition. Use 30 cold and 30 warm local samples and three cold and three warm samples per live priority site. Preserve raw samples. Serialize heavy builds and timings on the measurement Mac. Report UI and page latency separately. Keep failures in the report. Run focused checks per change and cargo xtask verify on the integrated Mac candidate before handoff. Document any outstanding failure accurately.

## Dispatch and ownership

Use one integrator and up to three workers if available. Serial execution uses the same graph. Resolve paths against BASE. Follow host worktree instructions for isolated checkouts and the codex/ prefix where applicable. Never reset another agent's work. No parallel writers on a shared checkout. If the repo has moved, update this register and preserve existing owners.

| First assignment after B | Exclusive write set | Deliverable before reassignment |
|---|---|---|
| Integrator + C | Root manifest and lock, crates/ae-embed/, crates/ae-embed-ffi/, shared shell and AppKit wiring, integration notes | API contract version, compilable client, thread and error rules, ownership map. Review contracts with P and H early. |
| H → U | Proposed apps/aux-rune/ only | Pinned host feasibility report, overlay and IME checks, adapter requirements, then functional shell against C. Request platform edits from integrator. |
| P discovery → P → I | crates/ae-ipc-schema/, crates/ae-ipc/, crates/ae-kernel/, crates/ae-renderer/ | Map page ownership and record process trace immediately. Implement transport against C after contract freeze. Submit extraction edits for shared shell files to integrator. |
| Q | tools/compat/, evidence/perf/moonshot03/, dedicated test fixtures | Baseline replay, negative tests and process/latency instrumentation. Independent verdict on each integrated milestone. |

After M1, reserve N in ae-net, J in ae-js-vm/ae-gc/ae-jit, D in ae-style/ae-layout/ae-paint/ae-raster/ae-gpu/ae-shader/ae-compositor, S in ae-storage/ae-storage-kv/ae-workers. Assign ae-runtime, ae-dom, ae-embed and shell changes by named file before each dispatch. W and A receive explicit files before edits. Assign the operator interface to U in the Rune workspace, and its engine endpoints to a separate owner in ae-agent and ae-devtools. Require the diagnostic view and authorized action test at M3. No agent owns a waiting lane permanently. Choose the next unblocked job by impact on process correctness, user responsiveness and demonstrated cross-site failures.

**Integration order.** Add compatible contracts and tests first. Merge a minimal child-rendered page, then the native host binding, then live navigation. Keep host and engine changes independently reversible. Compare enabled and reference paths during migration. Retire duplication only after both hosts pass and authorization permits removal. Re-run affected evidence on merged code. Never weaken unsafe budgets or count a simulated result as an integrated pass.

**Mapping to the existing roadmap.** C/H/U cover N18 and the host side of N10/N17. P/I cover N00/N12. N/S cover N02/N14. J covers N07–N09 and N13. D covers N04–N06, N10–N11 and N15. W covers N03/N09/N10/N14. A covers N15–N17/N19. Q supports N01/N20. N21 remains a separate acceptance decision. Do not mark a roadmap node accepted solely because this document's narrower outcome passed.

**Report format.** For every milestone return exact SHA, what Robert can try locally, component ownership trace, evidence paths, measured differences, regressions, open gates and next independent assignments. Keep a before/after table and a five-minute demonstration script. An architecture claim must include the code path, the runtime observation and an automated test that fails if the boundary is bypassed.
