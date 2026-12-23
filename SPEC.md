# Aux Engine: Master Build Specification

> Canonical engineering specification for **Aux Engine** (`ae-*`), a standalone, from-scratch Rust web engine designed to be built by autonomous AI engineering fleets. Built with zero legacy baggage, zero artificial nerfs, formal verification at the security core, and native embedder and AI-agent primitives baked directly into the engine.
>
> Every section and table row is a binding requirement. All product and architectural decisions are locked in Section 28.

## Contents

1. [Mission, Philosophy, and North-Star Targets](#1-mission-philosophy-and-north-star-targets)
2. [The Field Today and Why Legacy Engines Have Ceilings](#2-the-field-today-and-why-legacy-engines-have-ceilings)
3. [Architecture Principles](#3-architecture-principles)
4. [Process, Capability, and Security Architecture](#4-process-capability-and-security-architecture)
5. [Memory-Safety and Formal Verification Policy](#5-memory-safety-and-formal-verification-policy)
6. [Networking, Security Policies, and Speculative Loading](#6-networking-security-policies-and-speculative-loading)
7. [Parsing, Serialization, and Spec-Driven Codegen](#7-parsing-serialization-and-spec-driven-codegen)
8. [Event Loop, Navigation, Browsing Contexts, and Partitions](#8-event-loop-navigation-browsing-contexts-and-partitions)
9. [DOM, WebIDL Bindings, and the Dual-Region Unified GC](#9-dom-webidl-bindings-and-the-dual-region-unified-gc)
10. [Style Engine](#10-style-engine-ae-style)
11. [Layout Engine](#11-layout-engine-ae-layout)
12. [Text and Typography](#12-text-and-typography-ae-text)
13. [Paint, Hybrid GPU Raster, and Compositing](#13-paint-hybrid-gpu-raster-and-compositing-ae-paint-ae-raster-ae-compositor-ae-gpu)
14. [JavaScript Engine and Unified Optimizing Compiler](#14-javascript-engine-and-unified-optimizing-compiler)
15. [WebAssembly Engine](#15-webassembly-engine-ae-wasm)
16. [Media, Images, Graphics, WebNN, and Built-in PDF](#16-media-images-graphics-webnn-and-built-in-pdf)
17. [Platform APIs and Un-Nerfed WebExtensions](#17-platform-apis-and-un-nerfed-webextensions)
18. [Editing, Selection, Input, Forms, and IME](#18-editing-selection-input-forms-and-ime)
19. [Accessibility](#19-accessibility-ae-a11y)
20. [DevTools, Automation, and Observability](#20-devtools-automation-and-observability-ae-devtools)
21. [Standalone Embedding SDK and Reference Shells](#21-standalone-embedding-sdk-and-reference-shells-ae-embed-ae-shell-ae-shell-headless)
22. [Agent-Native Engine Features](#22-agent-native-engine-features-ae-agent)
23. [Performance, Memory, and Energy Engineering](#23-performance-memory-and-energy-engineering)
24. [Testing, Differential Oracles, and Fuzzing](#24-testing-differential-oracles-and-fuzzing)
25. [Own vs Reuse Matrix](#25-own-vs-reuse-matrix)
26. [Crate Map](#26-crate-map)
27. [Parallel AI-Fleet Build Order and Milestone Gates](#27-parallel-ai-fleet-build-order-and-milestone-gates)
28. [Locked Product Decisions](#28-locked-product-decisions)
29. [Master Execution Protocol for AI Build Agents](#29-master-execution-protocol-for-ai-build-agents)
30. [References](#30-references)

---

## 1. Mission, Philosophy, and North-Star Targets

Build **Aux Engine** (`ae-*`): the fastest, safest, leanest, and most standards-exact standalone web engine in existence, written from scratch in Rust. Aux Engine is completely independent of any specific browser shell: it ships as a clean multi-language embedding SDK (`ae-embed`) alongside a standalone headed reference browser (`ae-shell`) and a high-density headless runner (`ae-shell-headless`) suitable for desktop browsers, mobile browsers, WebView apps, CI testing, and autonomous agent fleets.

### Core Engineering Philosophy: Maximum Capability, Zero Nerfs

- **Guard against untrusted web content, never against the user or embedder.** Untrusted means remote origins, web pages, third-party iframes, downloaded images/fonts/media, and untrusted extensions. The host embedder, local machine, user-granted permissions, and authorized automation are never artificially degraded.
- **No artificial platform nerfs.** Ship the complete web platform: full device APIs behind explicit embedder-delegated permission prompts, pure-safe-Rust XSLT 1.0, un-nerfed WebExtensions (Manifest V3 plus blocking Manifest V2 `webRequest` and Native Messaging), and full-fidelity native agent APIs without forcing artificial bot-degradation onto embedder-authorized sessions.
- **Security comes from isolation, memory safety, and formal proofs — never from stripping capability.** Eliminate vulnerability classes at the untrusted boundary (verified parsing, capability scoping, strict site isolation, heap cage integrity, formal proofs) rather than imposing arbitrary caps or crippling web/extension APIs.

### North-Star Targets

Every target is measured against the best shipping engine on identical hardware and the exact same test revision.

| Area | Requirement | Measured by |
| --- | --- | --- |
| WPT overall | Pass rate strictly above the best shipping engine on the same revision, with **98.5%** as the floor across all standard directories (audited `wpt-exclusions.toml` strictly limited to non-standard vendor ad-tech or deprecated specs such as Topics, Protected Audience, and WebSQL). Denominator: one WPT revision, one manifest, one machine class; union of subtests reported by the compared engines; always report absolute Aux count, Chrome count, skipped, unrun, and manual. Note (open owner decision O12): 98.5% is above Chrome 160's 95.2% in §2; strictly above the best engine in every directory is the first line to cross. | `wpt.fyi`-format runs on every merge to `main` |
| WPT per directory | At or above the best shipping engine in every included top-level directory, including `css-break`, `css-text`, `css-grid`, `css-anchor-position`, `editing`, `IndexedDB`, `webrtc`, `webgpu`, and `wasm` | Per-directory CI dashboard; any regression blocks merge |
| Interop & Baseline | **100%** of current and prior Interop focus areas; **100%** of Baseline Widely Available and Newly Available features | Interop + `web-features` CI scoring |
| Test262 | **>= 99.8%** of non-staging tests across the interpreter and every JIT tier forced on; **100%** of Stage 4 features and **100%** of ECMA-262 Annex B web-compat tests | Merge-gated Test262 matrix across all 4 JS tiers |
| Spec parser suites | **100%** of `html5lib-tests`, WHATWG URL, WHATWG Encoding, MIME sniffing, Quirks Mode, and WebAssembly spec tests | Required CI job on every PR |
| Speedometer 3.x | Strictly above the fastest shipping engine on the same machine (moving target; e.g. Chrome reported 61 on M5 in June 2026 — always measure pinned Chrome on the same machine and day) | Pinned hardware perf lab, per merge |
| JetStream 3 | Strictly above the fastest shipping engine on the same machine (moving target; e.g. Chrome reported 469 on M5 in June 2026 — always measure pinned Chrome on the same machine and day) | Pinned hardware perf lab, per merge |
| MotionMark 1.3 | Strictly above the fastest shipping engine on the same machine | Pinned hardware perf lab, per merge |
| WebGPU & Wasm bench | At or above the fastest shipping engine on WebGPU compute/render and Wasm GC/SIMD suites | Pinned perf lab, nightly |
| Frame pacing | Zero dropped frames for compositor-driven scroll, pinch-zoom, and animations at full native display refresh rate (including 120–240 Hz VRR/ProMotion) | Frame-timing traces on scroll and interaction corpus |
| Input & startup latency | Input-to-photon latency at or below the best shipping engine; cold start to first paint **< 150 ms**; new site-isolated renderer launch **< 5 ms** via pre-warmed spare pool | Hardware latency rig, startup bench, Event Timing (INP) |
| Page load | LCP, INP, and CLS strictly better than the best shipping engine on the replayed top-sites corpus | Replayed top-sites corpus |
| Memory & energy | Per-tab and multi-tab RSS **<= 70% of Chromium** with full strict site isolation enabled; battery/energy draw at or below Safari on Apple Silicon | Memory and power corpus (10, 50, 200 tabs + idle/video/scroll) |
| Security | Zero memory-safety bugs reachable from safe Rust; zero C/C++ on the default web-content attack surface; renderer-to-OS escape requires **>= 2 independent boundary failures** | Unsafe audit ledger, continuous fuzz farm, formal proofs, external red team |
| Accessibility | **100%** of WPT `accname`, `wai-aria`, `html-aam`, `core-aam`, `svg-aam`; full VoiceOver, NVDA, Narrator, Orca, TalkBack task coverage | AT automation suites |
| Extensions | 100% pass on WPT WebExtensions suite plus real-world compatibility suite (uBlock Origin MV2/MV3, 1Password + Native Messaging, React DevTools, Vimium) | Automated extension compat suite |
| Agent-native loop | Incremental semantic tree + diff **< 0.5 ms**; event-driven action quiescence (zero fixed sleeps); CoW page fork **< 10 ms**; 100% bit-identical deterministic replay | Agent latency bench + WebArena/Mind2Web + determinism replay suite |

---

## 2. The Field Today and Why Legacy Engines Have Ceilings

*WPT overall pass rate, runs dated 27 to 29 Nov 2026, identical 1,152,171-test denominator:*

| Engine | WPT overall pass rate | Structural ceiling that Aux Engine eliminates |
| --- | --- | --- |
| Chrome 160 (Blink/V8) | 95.2% | 30M+ LoC C++ memory-safety debt; 4 GB V8 pointer-compression OOM ceiling; dual-GC (V8 + Oilpan) tracing boundary; heavy process/profile RAM bloat; MV3 `webRequest` nerfs |
| Ladybird alpha | 91.2% | Mid-migration from C++ to Rust; lacks multi-tier optimizing JIT, full site isolation, and modern fragmentation/GPU compositing parity |
| Firefox 163 (Gecko/SM) | 90.8% | Legacy layout architecture with weak fragmentation (`css-break` 52.6%); slower top-tier JS/Canvas throughput |
| Safari 257 TP (WebKit/JSC) | 89.3% | Refcounted DOM + JS wrapper overhead; weaker multi-platform and extension ecosystem |
| Servo 0.8 | 76.8% | External SpiderMonkey FFI boundary; weak fragmentation (`css-break` 15.2%); incomplete platform APIs |
| Blitz | 11.0% | Modular HTML/CSS renderer without full scripting, platform APIs, or browser isolation |

Chrome leads overall today, especially in fragmentation (`/css/css-break/`: Chrome 98.5%, Firefox 52.6%, Servo 15.2%), which is why unified fragmentation (`BreakToken`) is a foundational invariant of Aux Engine's layout architecture from day one.

---

## 3. Architecture Principles

1. **Memory safety by construction**: `#![forbid(unsafe_code)]`, strict pointer-cast Clippy denials (`ptr_as_ptr`, `ptr_cast_constness`, `as_ptr_cast_mut`), and nightly `-D implicit_provenance_casts` + Miri `-Zmiri-strict-provenance` workspace-wide; `unsafe` allowed only in a small audited set of Tier 1/2 crates backed by formal proofs; zero C/C++ on the default web-content attack surface.
2. **Spec-driven code generation**: Generate HTML state tables, WebIDL bindings/DOMJIT descriptors, CSS property/value grammars, ARIA/AAM tables, IPC codecs, and ISA lowering directly from canonical machine-readable specs (`webref`, WHATWG, W3C, ISLE) instead of hand-transcribing brittle tables.
3. **Dual-Region Unified Heap**: DOM, JS, and Wasm GC share one garbage-collected heap (zero JS↔DOM wrapper indirection, zero cross-heap leaks, direct DOMJIT field inlining), while DOM tree topology, attributes, style, and layout live in pinned dense Struct-of-Arrays (SoA) side-tables indexed by `NodeSlot(u32)` for cache-line-dense parallel traversal with zero GC stop-the-world coupling.
4. **No 4 GB heap ceiling**: 64-bit NaN-boxed register/stack `JsValue` (unboxed `f64` + inline `i32`) paired with shift-by-3 compressed 32-bit in-heap object pointers inside a **32 GB virtual heap cage** — matching V8's heap density while raising the per-isolate ceiling 8x and eliminating float boxing.
5. **Unified JS + Wasm optimizing compiler backend**: JS Tier 3 and Wasm Tier 2 share one low-level e-graph + SMT-verified ISLE + SSA register-allocation backend (`ae-codegen`), unlocking **zero-cost JS↔Wasm and Wasm↔DOM cross-inlining** and cutting compiler maintenance and verification surface in half.
6. **Clean-room hybrid tiered GPU rendering + exact CPU reference**: From-scratch instanced fast-path GPU batches (WebRender-class) for standard UI/CSS primitives + from-scratch sparse-strip/compute analytic path rasterizer for arbitrary paths/SVG/Canvas2D + direct bare-metal GPU HAL (`Metal 3/4` on macOS, `Vulkan 1.3` baseline / `1.4` fast path on Linux) and own WGSL/GLSL shader compiler (`ae-shader`), paired with an exact deterministic CPU rasterizer for tests, fallback, and deterministic replay.
7. **Parallel by default across every core**: Work-stealing parallel style, layout, text shaping, paint recording, rasterization, image/media decoding, GC marking/sweeping, and off-thread JS/Wasm parsing and compilation.
8. **Main thread stays lean**: Scrolling, pinch-zoom, video playback, and transform/opacity/filter/scroll-driven animations run off the main thread and never wait on script.
9. **Strict site isolation with lightweight partitions**: Every site/origin is process-isolated with unforgeable capabilities, pre-warmed spare renderer pools (< 5 ms launch), shared CoW read-only snapshots, and lightweight kernel-managed storage/cookie partitions decoupled from windows.
10. **Oracles and proofs live from M0**: Differential testing against Chromium/Gecko/V8/JSC, fuzzing, WPT/Test262, perf gates, and formal proof harnesses run on every merge starting at M0 — never deferred to late hardening.

---

## 4. Process, Capability, and Security Architecture

```mermaid
flowchart TD
  kernel["Browser Kernel<br/><small>UI-free broker, partitions, capabilities, spare pool</small>"]
  r1["Renderer: Site A<br/><small>DOM, JS, Wasm, style, layout</small>"]
  r2["Renderer: Site B<br/><small>Out-of-process iframe</small>"]
  spare["Pre-warmed Spare Pool<br/><small>sandboxed idle renderers</small>"]
  ext["Extension Host<br/><small>one process per extension ID</small>"]
  dec["Decoders: per Site<br/><small>image, font, media, PDF</small>"]
  gpu["GPU Process<br/><small>compositor, raster, WebGPU, WebGL, WebNN</small>"]
  net["Network Process<br/><small>TLS, QUIC, H1/H2/H3, ORB, cache, cookies</small>"]
  sto["Storage Process<br/><small>MVCC store, IndexedDB, OPFS, Cache API</small>"]
  aud["Audio Process<br/><small>Web Audio, output, capture, PCM tap</small>"]
  util["Utility Processes<br/><small>print/PDF export, PAC, spellcheck, native messaging</small>"]

  kernel -->|capabilities| r1
  kernel -->|capabilities| r2
  kernel -->|specialize| spare
  kernel -->|manifest capabilities| ext
  r1 -->|display lists| gpu
  r2 -->|display lists| gpu
  r1 -->|site fetch handle| net
  r1 -->|partitioned storage handle| sto
  r1 -->|bytes in, frames out| dec
  r1 -->|audio stream| aud
  ext -->|scoped APIs| kernel
```

### Process Taxonomy

| Process | Owns | Trust & Isolation |
| --- | --- | --- |
| Browser Kernel (`ae-kernel`) | UI-free broker: navigation, profiles/storage partitions, permissions, process pool, capability minting, accessibility host, DevTools/Agent broker | Trusted; never parses untrusted web HTML, CSS, JS, images, fonts, or media |
| Renderer (one per site or origin) | HTML, CSS, DOM, JS, Wasm, style, layout, paint recording for exactly one site (or one origin under origin isolation) | Strictest OS sandbox; zero filesystem, network, GPU, or display-server socket access |
| Pre-warmed Spare Renderer Pool | 1–2 idle sandboxed renderer processes pre-initialized with CoW startup snapshot, UA stylesheet, and ICU4X `mmap` | Identical strictest sandbox; specialized on navigation in < 5 ms |
| GPU (`ae-gpu`) | Compositor, rasterizer, OS surface delegation, hardware video overlays, WebGPU/WebGL/WebNN command validation | Sandboxed; validates every display list, shader, and command buffer; crash-recoverable without losing tabs |
| Network (`ae-net`) | Sockets, DNS, TLS, QUIC, HTTP/1.1/2/3, ORB/CORB enforcement, HTTP cache, cookie jars, proxy/mTLS | Sandboxed; all state keyed by `(StoragePartitionId, TopLevelSite, FrameSite)` |
| Storage (`ae-storage`) | Pure-Rust MVCC engine, IndexedDB, Cache API, OPFS, Web Storage, Storage Buckets, quota, CoW overlays | Sandboxed; scoped to one directory capability per `(StoragePartitionId, StorageKey)` |
| Decoder (per site) | Image decode, WOFF2/font sanitization, media demux & software decode, PDF parsing | Strictest sandbox; spawned per site so a decoder flaw cannot cross sites |
| Audio (`ae-audio`) | Web Audio render graph, OS audio output/capture, read-only embedder PCM audio tap | Sandboxed; real-time thread priority |
| Extension Host (per extension ID) | Extension service worker / background page, extension API dispatch | Sandboxed per extension; holds only capabilities granted by its manifest and user permissions |
| Utility (per task) | Print/vector PDF export, sandboxed PAC script evaluator, spellcheck, Native Messaging broker, crash reporter | Ephemeral sandboxed process per task |

### Site Isolation and OOPIFs

- Strict site isolation is mandatory on every OS regardless of memory class: one site per renderer, cross-site iframes in Out-of-Process Iframes (OOPIFs), and origin isolation whenever `Origin-Agent-Cluster`, COOP+COEP, or `Document-Isolation-Policy` applies.
- Cross-process OOPIF coordination is first class in the kernel and compositor:
  - Hit-testing resolves through nested 3D transforms and clips across renderer boundaries in the compositor.
  - Keyboard focus traversal (`Tab`), scroll chaining, selection, find-in-page, printing/PDF pagination, and accessibility tree stitching span arbitrary OOPIF nesting depths seamlessly.
- Any renderer requesting a resource outside its minted capabilities is terminated immediately and logged as a security violation.

### OS Sandbox Policies

| OS | Mandatory Sandbox Policy |
| --- | --- |
| macOS | Deny-by-default Seatbelt profile applied before any web byte enters; zero WindowServer / IOKit / pasteboard / filesystem access in renderers; Hardened Runtime; library validation; minimal Mach port allowlist |
| iOS | `BrowserEngineKit` WebContent, Rendering, and Networking extensions in every region where Apple permits alternative engines |
| Linux | User, PID, Mount, and Network namespaces; per-process-type `seccomp-BPF` allowlist; Landlock filesystem isolation; zero X11 or Wayland socket in renderers |
| Windows | Less Privileged AppContainer (LPAC), restricted token, untrusted integrity level, `win32k` syscall lockdown, Job object limits, ACG + CIG in No-JIT renderers |
| Android | `isolatedProcess` services per renderer, `seccomp-BPF`, strict site isolation across all memory tiers |

### Capability-Based IPC (`ae-ipc-schema`, `ae-ipc`)

- Single declarative IDL in `ae-ipc-schema` defines every cross-process interface with explicit version tags, bounded collection sizes, and typed handle fields.
- The schema compiler emits:
  1. Safe Rust message structs and async RPC traits.
  2. **Vest-verified zero-copy decoders** (proven memory-safe, total, and round-trip exact).
  3. **Structure-aware `cargo-fuzz` targets** per interface.
- Bulk payloads (display lists, decoded frames, image bitmaps, audio buffers, SHM DOM snapshots) travel through **sealed read-only shared-memory rings** (single writer, verified bounds, receiver validates header invariants before mapping).
- Capabilities are unforgeable OS handles / kernel-signed tokens minted exclusively by `ae-kernel`. No sandboxed process can name a resource by URL, path, or raw integer ID.
- Every receiver validates every incoming message assuming the sender is fully compromised; any protocol violation terminates the sender.

### Defense-in-Depth Inside the Renderer

- **32 GB Heap Sandbox Cage**: All untrusted JS and Wasm GC heap memory resides inside a reserved 32 GB virtual address cage using shift-by-3 compressed 32-bit references. Any reference outside the cage (DOM native handles, compiled code, IPC channels, backing stores) goes through a **type-tagged External Pointer Table** outside the cage. Bytecode, JIT code pointers, hidden-class descriptor metadata, and GC mark structures live in a separate **Trusted Space** unreachable by in-cage corruption.
- **JIT Hardening**: Strict W^X with per-thread toggling (`pthread_jit_write_protect_np` on Apple Silicon, Intel MPK where available); constant blinding on attacker-controlled immediates; optional **Out-of-Process JIT Compilation** mode for high-security policies where the renderer never holds writable-executable pages.
- **Spectre & Side-Channel Defenses**:
  - ORB/CORB enforced in `ae-net` *before* cross-origin payloads ever enter a renderer's address space.
  - `SharedArrayBuffer` and uncoarsened high-resolution `performance.now()` gated on `crossOriginIsolated` (COOP + COEP) per spec (never coarsening local DevTools/Perfetto telemetry).
  - Speculative bounds-check masking (branchless index masking + `csdb` on ARM64 / `cmov` mask on x86-64) emitted by the JIT on every bounds-checked array, typed-array, and Wasm memory load.
- **Hardware CFI & Memory Tagging**: ARM64 Pointer Authentication (PAC) + Branch Target Identification (BTI); x86-64 CET Shadow Stacks + IBT; ARM MTE / Apple Enhanced MTE on Tier 2 allocators wherever exposed by the OS.
- **Per-Site No-JIT Mode**: Configurable per-origin or embedder policy running the hyper-tuned assembly interpreter + cached bytecode with zero JIT code pages.

---

## 5. Memory-Safety and Formal Verification Policy

| Tier | Scope | Mandatory Evidence |
| --- | --- | --- |
| **Tier 0: Forbidden** | Default across the entire workspace (`#![forbid(unsafe_code)]`, strict Clippy pointer-cast denials, nightly `-D implicit_provenance_casts`): HTML/CSS/XML/XSLT/URL parsers, style, layout, text layout, networking logic, Fetch/CORS/CSP, storage engine logic, DOM logic, WebIDL glue, accessibility, DevTools, extensions, agent API, PDF parser | Zero `unsafe` lines enforced by `rustc` |
| **Tier 1: Contained** | Shared-memory IPC rings, runtime-dispatched SIMD kernels, OS sandbox/window/audio/codec FFI shims, lock-free queues | Every `unsafe` block carries a structured `// SAFETY:` proof comment; Miri strict-provenance + Loom concurrency tests; Kani bounded harnesses; independent verifier-agent audit |
| **Tier 2: Core Runtime** | Unified GC heap & barriers, object model, 32 GB heap sandbox & External Pointer Table, macro-assembler, JIT code emission/patching, interpreter dispatch, OSR/deopt | Verus / Kani proofs of stated invariants; Lean 4 formal model of speculation/deopt; SMT verification of ISLE lowering; continuous Fuzzilli + differential fuzzing; HWASan/MTE in test fleets |

### Governance & Supply Chain

- **Unsafe Ledger Ratchet**: CI tracks exact `unsafe` block and line counts per crate in `security/unsafe-ledger.toml`. Counts may only decrease unless an explicit architectural exception with proof artifacts is approved.
- **Zero C/C++ Default Attack Surface**: All parsing, styling, layout, text shaping, font parsing, image decoding, storage, TLS/QUIC/HTTP, WebRTC, XSLT, and PDF run in pure Rust (with `aws-lc-rs` formally verified constant-time crypto primitives as the sole cryptographic assembly dependency). Any optional legacy software codec fallback (if ever enabled) is compiled with **Fil-C** and confined to a dedicated per-site sandboxed decoder process.
- **Dependency Hygiene**: All external crates are pinned, vendored, audited via `cargo-vet` and `cargo-deny`, fuzzed inside our harness, and any `unsafe` inside a dependency counts against its caller's unsafe ledger.

### Formally Verified Components

| Component | Verification Method | Proven Property |
| --- | --- | --- |
| IPC message decoders | Vest-style verified parser generation from `ae-ipc-schema` | Memory safety, totality, bounded allocation, encode/decode round-trip |
| Media, image, font, & PDF container parsers | Vest-verified parsers for PNG, JPEG, WebP, AVIF, JXL, GIF, ICO, BMP, OpenType tables, WOFF2, MP4/WebM/Ogg boxes, PDF xref/objects | Zero OOB reads, zero panics, bounded memory allocation |
| WHATWG URL parser | Verus proofs against executable spec state machine | State-machine equivalence and totality |
| JIT ISLE lowering rules | SMT verifier (Crocus-style) over declarative ISLE rules | Every rewrite/lowering rule preserves exact bit-vector semantics |
| JIT speculation, guards, OSR & deopt | Lean 4 model of guards + frame reconstruction + per-compilation translation validation in fuzzing | Any failed guard reconstructs exact interpreter state bit-for-bit |
| Bounds-check elimination | SMT-checked range analysis | Zero eliminated bounds checks that can ever fail at runtime |
| GC barriers, safepoints, & cage safety | Verus model of tri-color SATB invariants + External Pointer Table type safety | No reachable object freed; no in-cage write can forge an external pointer |
| Regex linear engine | Equivalence proof between linear NFA/DFA automaton and backtracking engine on supported subset | Identical match semantics with guaranteed `O(n)` runtime |
| Pointer provenance audit | Miri strict-provenance + CHERI purecap CI canary on portable core crates (`ae-base`, `ae-gc` logical core, `ae-ipc` decoders) | Zero pointer-provenance UB |

---

## 6. Networking, Security Policies, and Speculative Loading

- **Protocols**: HTTP/1.1, clean-room HTTP/2 (`ae-h2`, including RFC 8441 Extended CONNECT WebSockets), and clean-room HTTP/3 (`ae-h3`) over QUIC (`quinn`) with full RFC 9218 Extensible Priorities, 0-RTT for idempotent requests, connection migration, ECN, GSO/GRO batching, connection coalescing, Happy Eyeballs v3, `103 Early Hints`, `Expect: 100-continue`, `Alt-Svc`, HTTPS/SVCB DNS records. Multipath QUIC (RFC 10069) is watch-only and not funded.
- **TLS & Trust**: `rustls` on `aws-lc-rs` with `X25519MLKEM768` hybrid post-quantum key exchange preferred by default, Encrypted Client Hello (ECH, RFC 9849), OS & enterprise root CAs via `rustls-platform-verifier`, mTLS client certificates via embedder/OS Keychain delegate, Certificate Transparency enforcement, and CRLite revocation.
- **DNS**: DoH, DoT, and DoQ via `hickory-dns`, with clean fallback to OS resolver, mDNS (`.local`), and enterprise split-horizon DNS.
- **Proxies & Auth**: System proxy auto-detection, sandboxed PAC script execution in an ephemeral utility process, HTTP CONNECT, SOCKS5, HTTP authentication delegates (Basic, Digest, Negotiate/Kerberos), and captive-portal detection.
- **Full Fetch & Web Security Specs**: CORS, ORB/CORB (enforced in `ae-net`), CSP Level 3, Trusted Types, Sanitizer API (`setHTML`), Subresource Integrity (SRI), Integrity-Policy, COOP, COEP, CORP, `Document-Isolation-Policy`, Mixed Content upgrading, HSTS preload, Fetch Metadata (`Sec-Fetch-*`), Client Hints (`Sec-CH-UA-*`), Private Network Access, `Clear-Site-Data`, streaming Fetch uploads, and byte-range requests/caching.
- **HTTP Cache & Compression**: RFC 9111 cache keyed by `(StoragePartitionId, TopLevelSite, FrameSite)`, `stale-while-revalidate`, byte-range video caching, **Compression Dictionary Transport** (RFC 9842, shared-dictionary Brotli/Zstd), plus streaming Brotli, Zstandard, Gzip, and Deflate directly into parsers.
- **Cookies & Partitioning**: RFC 6265bis, `SameSite` defaults, CHIPS partitioned cookies, full **Storage Access API** (`document.requestStorageAccess` / `requestStorageAccessFor`) so enterprise SSO/OAuth and embedded widgets work seamlessly, bounce-tracking mitigation, and embedder-configurable per-partition/per-site third-party cookie policy (partitioned by default, overridable without friction).
- **Storage & Network Partitioning**: Every socket pool, DNS cache, HTTP cache, cookie jar, service worker, BroadcastChannel, and storage API is keyed by `(StoragePartitionId, TopLevelSite, Origin)`.
- **User-Agent, Client Hints, & Optional URL Reputation**: Sends a Chromium-compatible `User-Agent` by default for zero real-world site breakage while identifying as `"AuxEngine"` in `Sec-CH-UA` Client Hints (with global and per-site override APIs). Provides an optional embedder `UrlReputationDelegate` and built-in OHTTP hash-prefix client for privacy-preserving Safe Browsing lookups, off by default in core and never hard-blocking user overrides.
- **Realtime & Speculation**: WebSocket (over H1/H2/H3), WebTransport over HTTP/3, Server-Sent Events, Beacon, `fetchLater`, `preconnect`, `preload`, `modulepreload`, and full **Speculation Rules** (prefetch + full background prerender with instant activation).

---

## 7. Parsing, Serialization, and Spec-Driven Codegen

- **Spec-Driven Generation (`ae-specgen`)**: Ingests pinned W3C `webref` snapshots, WHATWG HTML/DOM/URL tables, and ARIA/AAM specs at build time to generate:
  - HTML5 tokenizer and tree-builder state tables.
  - CSS property/value parsers, initial/inherited value descriptors, typed OM structs, and interpolation curves.
  - WebIDL bindings, GC cell layouts, and JIT DOM intrinsic metadata.
  - HTML-AAM / Core-AAM role & state mapping tables.
- **HTML (`ae-html`)**:
  - Spec-exact WHATWG tokenizer and tree builder with runtime-dispatched SIMD scanning (NEON/AVX2/AVX-512) for text runs, tag names, and attributes.
  - **Speculative off-thread tokenizer + preload scanner**: Runs ahead of blocking `<script>` tags to immediately kick off fetches, CSS parsing, and JS bytecode compilation, feeding zero-copy token batches to the main-thread tree builder with exact synchronization points for blocking `<script>`, `document.write`, synchronous custom-element upgrades, and `MutationObserver`.
  - **`HTMLFastPathParser`**: Dedicated verified fast-path for `innerHTML`, `setHTML`, `insertAdjacentHTML`, and `DOMParser` covering common HTML fragments at 5–10x speed (critical for Speedometer 3 and SPA frameworks) with instant zero-side-effect fallback to the full tree builder on any complex construct (tables, foreign content, foster parenting, quirky entities).
  - Full Declarative Shadow DOM, `<template>`, SVG & MathML foreign content, and exact **WHATWG Quirks Mode & Limited-Quirks Mode**.
- **CSS (`ae-css`)**:
  - CSS Syntax Level 3 streaming tokenizer, generated typed property/value parsers, and compiled Selectors Level 4 matcher (`:has`, `:is`, `:where`, `:nth-child(of S)`, `@scope`, CSS Nesting).
  - Parsed stylesheets are immutable, content-addressed, and shared across documents and same-site processes, alongside a precompiled CoW user-agent stylesheet.
- **URL & Encoding (`ae-url`, `ae-encoding`)**: Formally verified WHATWG URL parser + IDNA via ICU4X; `encoding_rs` with WHATWG sniffing, BOM, and `<meta charset>` prescan.
- **XML, XHTML, & Pure-Rust XSLT (`ae-xml`, `ae-xslt`)**: Streaming namespace-aware XML 1.0 + XHTML parser and a **pure-safe-Rust XSLT 1.0 / XPath 1.0 engine** (`#![forbid(unsafe_code)]`, zero `libxslt` exposure, full spec compliance with zero nerf). *(Pending owner decision: proposal to freeze XSLT 1.0 as-is with no new work; this requirement remains unchanged until approved.)*
- **JSON, JS Modules, & Import Maps**: SIMD JSON parser, off-thread JS/CSS/JSON module parsing, import maps, and content-hashed bytecode cache.

---

## 8. Event Loop, Navigation, Browsing Contexts, and Partitions

- **WHATWG HTML Event Loop (`ae-runtime`)**:
  - Exact task queues partitioned by task source (DOM manipulation, user interaction, networking, history traversal, timers, IndexedDB, messaging) with priority scheduling (input > rendering > foreground network > idle > throttled background).
  - Exact **microtask checkpoint** semantics after every script evaluation, event listener, callback, and promise reaction.
  - Exact **Update the Rendering** step locked to compositor VSync:
    1. Flush pending animation frames & Scroll-Driven Timelines (`requestAnimationFrame`).
    2. Run `ResizeObserver` notifications with spec depth-limit loop.
    3. Run `IntersectionObserver` observations.
    4. Interleaved Style + Layout convergence (for container queries and anchor positioning).
    5. Paint recording & display-list + property-tree commit to compositor.
    6. Schedule `requestIdleCallback` and incremental GC slices in remaining frame slack.
- **Browsing Contexts, `WindowProxy`, & Security**:
  - Exact `WindowProxy`, `Window`, and `Location` cross-origin access checks (`CrossOriginGetOwnPropertyHelper`, `CrossOriginPropertyFallback`) spanning local frames and OOPIFs.
  - Agent clusters, origin-keyed agent clusters, `postMessage` / `MessageChannel` / `BroadcastChannel` structured clone + transferable ownership across processes.
- **Navigation, Session History, & BFCache**:
  - Centralized traversable session history in `ae-kernel` coordinating multi-process OOPIF navigations, same-document navigations, and the **Navigation API** (`window.navigation`).
  - **Back/Forward Cache (BFCache)**: Preserves every spec-eligible page (DOM, JS heap, layout fragments) in a frozen state for instant 0 ms back/forward restoration, evicting cleanly on spec triggers or memory pressure.
  - **Speculation Rules Prerendering**: Renders predicted navigations in an isolated hidden renderer with capability restrictions (deferred audio/prompts/storage writes) and swaps atomically on activation.
- **Lightweight Decoupled `Profile` & `StoragePartition` Primitives**:
  - Unlike Chromium's monolithic `Profile` objects that force heavy process and window duplication, `ae-kernel` decouples `StoragePartitionId` (cookies, storage, cache, extensions) from `Window` and `WebView`.
  - Any embedder (traditional multi-profile browser, container-tabs browser, workspace browser, or multi-tenant headless runner) can run multiple isolated or shared partitions inside a single window, switch between them in < 1 ms, and share read-only CoW engine assets (JS snapshot, UA styles, font tables, compiled code caches) across all partitions.

---

## 9. DOM, WebIDL Bindings, and the Dual-Region Unified GC

### The Dual-Region Unified Heap Architecture

| Design | Precedent | Verdict |
| --- | --- | --- |
| Refcounted DOM + JS wrappers | WebKit | Cross-boundary leak classes, wrapper allocation/lookup on every access, two object models |
| Dual GCs with cross-heap tracing | Blink Oilpan + V8 | Two allocators, cross-heap tracing overhead, C++ discipline required |
| External embedded JS engine | Servo + SpiderMonkey | FFI rooting barrier, DOM invisible to JIT, engine not owned |
| **Dual-Region Unified Heap (chosen)** | Ladybird LibGC + Nova DoD + `gc-arena` evolved | Zero wrappers, one GC, DOMJIT field inlining, AND cache-line-dense SoA parallel style/layout with zero GC stop-the-world coupling |

**How the two regions work together:**

1. **Unified Moving GC Heap (`ae-gc`)**: Every web-exposed DOM, CSSOM, Event, and Web API object is a native GC cell in the unified JS/Wasm/DOM heap (inside the 32 GB shift-by-3 compressed pointer cage). JS properties, prototypes, expandos, and closures live directly on the object — `node.firstChild` or `el.id` in JIT code compiles to a single guarded load with zero wrapper indirection.
2. **Pinned Dense SoA Structural & Pipeline Tables (`ae-dom` / `ae-style` / `ae-layout`)**: Every DOM `Node` GC cell carries a compact `NodeSlot(u32)` index into pinned Struct-of-Arrays tables holding tree links (`parent`, `first_child`, `last_child`, `prev_sibling`, `next_sibling`), tag/namespace/id atoms, class bitsets, ancestor Bloom filters, attribute spans, text slices, computed styles, layout fragments, and paint cache IDs.
   - When the GC sweeps a dead DOM node, its `NodeSlot` is returned to a typed free-list.
   - Parallel style and layout worker threads read pure dense SoA arrays through an immutable `LayoutSnapshot` view — **they never chase movable JS heap pointers**, achieve near-100% cache-line utilization, and never stall concurrent GC marking or nursery collection.

### GC Design (`ae-gc`)

- **Generational + Mark-Region**: Bump-allocated nursery with parallel copying scavenger; old space using Immix/LXR-lineage mark-region blocks with opportunistic evacuation/compaction.
- **Low-Latency Concurrency**: Concurrent & parallel snapshot-at-the-beginning (SATB) marking; main-thread pauses limited to root scan and brief final remark (target p99 pause **< 0.5 ms**).
- **Compile-Time Precise Rooting**: Lifetime-branded `Gc<'gc, T>` handles and `GcScope` (in the lineage of `gc-arena` and Nova) make unrooted references across safepoints a **Rust compile error**.
- **Automatic Write Barriers**: Generated inside every WebIDL/VM field mutator so hand-written code cannot omit a barrier.
- **Weakness & Ephemerons**: Native `WeakRef`, `FinalizationRegistry`, ephemeron `WeakMap`/`WeakSet`, and DOM weak caches (including `MutationObserver` and event listener liveness rules).
- **Multi-Heap, Cold Snapshots, & Memory Return**: Per-site main heap inside its 32 GB cage; dedicated heaps for Workers; `SharedArrayBuffer` backed outside the GC; serializable heap snapshots for instant Realm boot and page hibernation; idle/frame-aware scheduling plus aggressive background-tab compaction releasing pages via `madvise(MADV_FREE)` / `VirtualAlloc(MEM_RESET)`.

### WebIDL Codegen (`ae-webidl`) and Full DOM (`ae-dom`)

- Parses the full W3C `webref` WebIDL corpus to generate GC cell layouts, typed field accessors, overload dispatchers, argument coercions, `[CEReactions]`, `[SameObject]`, `[LegacyUnforgeable]`, `[LegacyNullToEmptyString]`, exposure sets, and **JIT DOM intrinsic descriptors** (purity, side-effect bitmask, return type, direct SoA/cell field offset).
- Full DOM specification: Shadow DOM (open, closed, declarative, `delegatesFocus`, `slotAssignment: manual`), slots, Custom Elements with scoped registries (`CustomElementRegistry`), `MutationObserver`, `AbortController`/`AbortSignal` (`any`, `timeout`), `EventTarget` & full capture/target/bubble/composed dispatch, `document.all` (`IsHTMLDDA`), Popover API, `<dialog>`, Invoker Commands (`commandfor`/`command`), and Fullscreen API.

---

## 10. Style Engine (`ae-style`)

> **Implementation note:** Parallel restyle is **not yet implemented** on `main` (style sharing cache, rule tree, and Bloom filter are present; see [docs/STATUS.md](docs/STATUS.md)).

- **Parallel Restyle**: Work-stealing parallel traversal over dense SoA `NodeSlot` arrays (Stylo architecture), with a style-sharing cache, matched-properties cache, rule tree, ancestor Bloom filters, and computed-value sharing.
- **Compiled Selectors**: Selectors Level 4 compiled into compact matching bytecode bucketed by rightmost id, class, tag, attribute, and pseudo-class, with SIMD fast-paths for common chains.
- **Dependency-Precise Invalidation**:
  - Per-feature invalidation sets for id, class, attribute, and state changes.
  - Exact sibling and upward `:has()` invalidation with subject tracking (never falling back to full-document restyle).
  - Container size, style, and scroll-state query invalidation coupled to layout changes.
  - `@starting-style` initial transition state tracking.
- **Complete Modern CSS**:
  - `@layer`, `@scope`, CSS Nesting, `@property` registered custom properties, `revert`, `revert-layer`, CSS Typed OM (`attributeStyleMap`, `computedStyleMap`).
  - CSS Color 4 & 5 (`oklch`, `oklab`, `display-p3`, `rec2020`, `color-mix()`, relative color syntax, `contrast-color()`, `light-dark()`, HDR colors).
  - Container queries (size, style, scroll-state), CSS Anchor Positioning, typed `attr()`, `if()`, `@function`, `calc-size()`, `interpolate-size`, and WebCompat `-webkit-*` standard aliases.
- **Interleaved Style + Layout Pipeline**: Unified loop handling container queries and anchor positioning with spec-defined bounded convergence.
- **Animations**: CSS Transitions, CSS Animations, Web Animations API, Scroll-Driven and View-Driven Timelines, Same-Document and Cross-Document View Transitions, with automatic promotion of transform, opacity, clip-path, filter, and backdrop-filter animations to the compositor thread.
- **Native Perceptual Auto Dark Mode & Theme Hooks**: Built directly into `ae-style`/`ae-paint` using perceptual Oklch lightness/chroma remapping (preserving photos, videos, and semantic hues), toggleable globally, per partition, or per site, plus clean embedder accent-color propagation (`accent-color`, `::selection`, focus rings).

---

## 11. Layout Engine (`ae-layout`)

> **Implementation note:** Parallel layout is **not yet implemented** on `main` (see [docs/STATUS.md](docs/STATUS.md)).

Built strictly on the **4-pillar LayoutNG immutable fragment architecture** so modern layout, incremental caching, parallelism, and fragmentation work cleanly together from day one:

1. **`ConstraintSpace`**: Immutable input describing available inline/block sizes, writing mode, percentage resolution bases, BFC offset, and fragmentation line/block limits.
2. **`ExclusionSpace`**: Immutable geometry of active floats and CSS `shape-outside` polygons threaded functionally through block formatting contexts.
3. **`BreakToken`**: Immutable resumption state emitted whenever a fragment breaks across a page, column, region, or line — unifying pagination, multicol, print/PDF, and line breaking in **one** fragmentation engine (`break-before`, `break-after`, `break-inside`, `orphans`, `widows`, `box-decoration-break: clone/slice`).
4. **`FragmentTree`**: Immutable physical/logical fragment output serving as the **single source of truth** for paint, hit-testing, CSSOM View (`getBoundingClientRect`, `offset*`, `scroll*`), caret/selection geometry, IME candidate positioning, accessibility bounds, and semantic geometry.

### Formatting Contexts & Parallelism

- **Flat Inline Layout Pipeline**: Each inline formatting context flattens into a contiguous `InlineItems` array (text runs, open/close tags, atomic inlines, floats, bidi controls); UAX 9 Bidi + HarfRust shaping execute once over the flat buffer, followed by line breaking straight into immutable line fragments.
- **Every Formatting Context**: Block, Inline, Floats & CSS Shapes, Flexbox, CSS Grid with **Subgrid** and **Grid Lanes / Masonry**, Tables (auto & fixed layout, fragmented `<thead>`/`<tfoot>`, border-collapse), Multi-column, Ruby, Positioned/Fixed/Sticky + **Anchor Positioning**, **MathML Core**, and **Native SVG layout**.
- **Logical Writing Modes End-to-End**: `horizontal-tb`, `vertical-rl`, `vertical-lr`, `sideways-rl`, `sideways-lr`, `text-combine-upright`.
- **Parallel & Incremental**:
  - Independent formatting contexts and `MinMaxSizes` intrinsic sizing execute in parallel via work-stealing.
  - `LayoutResult` is memoized by `(NodeSlot, ConstraintSpace)` with strict relayout boundaries (`contain: size/layout/strict`, fixed-size boxes, `content-visibility: auto` + `contain-intrinsic-size`), allowing unchanged subtrees to reuse fragments in `O(1)`.
- **Scrolling**: Scroll containers, CSS Scroll Snap, `overscroll-behavior`, scroll anchoring, `scrollbar-gutter`, `scrollbar-color`/`width`, and scroll-state queries.

---

## 12. Text and Typography (`ae-text`)

- **Unified Font & Shaping Stack**: `HarfRust` for OpenType shaping + `Skrifa` / `read-fonts` for font table parsing, metrics, variable font axes (`wght`, `opsz`, `wdth`, custom axes), and hinting — sharing one zero-copy font representation with zero FreeType dependency.
- **Unicode & Segmentation**: `ICU4X` for Bidi (UAX 9), Line Breaking (UAX 14), Grapheme/Word/Sentence segmentation (UAX 29), Normalization, and Case Mapping, plus dictionary/ML segmenters for Thai, Lao, Khmer, Burmese, Chinese, and Japanese.
- **Paragraph-Level Line Breaking**: Full support for `text-wrap: balance`, `text-wrap: pretty` (Knuth-Plass-class optimal line breaker), `text-wrap: stable`, `hyphens: auto` with bundled hyphenation dictionaries, `hanging-punctuation`, and `initial-letter`.
- **Font Discovery & Fallback**: Per-script, per-cluster fallback with OS enumeration via CoreText (macOS/iOS), DirectWrite (Windows), and fontconfig (Linux); fallback decision cache; `unicode-range` subsetting; `font-display`; CSS Font Loading API; synthetic bold/oblique synthesis when faces are absent.
- **Color Fonts & Emoji**: `COLRv1`, `COLRv0`, `sbix`, `CBDT`/`CBLC`, and `SVG-in-OpenType`, with full ZWJ sequences and variation selectors.
- **Sandboxed Web Fonts**: WOFF2/WOFF decompression and Vest-verified OpenType sanitization run inside the per-site decoder process before any font table enters the renderer or GPU process.
- **Glyph Rasterization**: Subpixel-positioned outline rasterization into a GPU glyph atlas cache, paired with an exact deterministic CPU path for reference tests.
- **Parallel Execution**: Word/run shaping cache shared across layout worker threads.

---

## 13. Paint, Hybrid GPU Raster, and Compositing (`ae-paint`, `ae-raster`, `ae-compositor`, `ae-gpu`)

> **Implementation note:** Live GPU raster is **not yet implemented** on `main` (see [docs/STATUS.md](docs/STATUS.md)).

- **PaintNG Display Lists & Property Trees**: Paint emits cached per-box display items plus **Paint Property Trees** (Transform, Clip, Effect, Scroll). Unchanged boxes reuse cached display items; compositor transforms, clips, opacity, and scroll offsets update with zero repaint.
- **Hybrid Tiered GPU Renderer (`ae-raster`)**:
  - **Tier A — Instanced Fast-Path Batches (WebRender-class)**: Solid quads, rounded borders, analytic SDF box-shadows, linear/radial/conic gradients, textured image/video quads, and cached glyph runs batched into minimal draw calls — eliminating compute setup overhead on typical UI frames and dominating MotionMark Leaves/Multiply/Design.
  - **Tier B — Clean-Room Sparse-Strips & Compute Analytic Path Renderer**: From-scratch fine-tile sparse-strip and compute rasterizer for arbitrary Bezier paths, SVG, Canvas 2D, and complex fills/strokes/masks — dominating MotionMark Paths/Arcs/Suits over one unified IR with Tier A. Benchmark direct strip drawing before building the fine-tile compute stage.
  - **Tier C — Render-Graph Effects & 3D**: Multi-pass `backdrop-filter`, full CSS/SVG filter graphs, `mix-blend-mode`, and 3D `preserve-3d` BSP plane splitting.
  - **Direct Bare-Metal GPU HAL (`ae-gpu`) & Shader Compiler (`ae-shader`)**: Owned native `Metal 3/4` (macOS Apple Silicon) and `Vulkan 1.3` baseline / `1.4` fast path (Linux; descriptor heaps later) backends with zero external GPU wrapper abstraction tax (plus clean backend trait for future D3D12), paired with an owned WGSL/GLSL → MSL/SPIR-V compiler (`naga` used strictly as a differential verification oracle).
  - **Exact Deterministic CPU Rasterizer**: Guaranteed bit-identical pixels across CPUs (fixed-point/non-FMA IEEE-754) for deterministic agent mode, record/replay, canonical reftests, and headless no-GPU execution. Every GPU backend is continuously validated against the CPU golden reference (strictly **<= 1 LSB per channel** tolerance on anti-aliased edges, zero missing/extra geometry).
- **Tiling & Off-Main-Thread Compositor (`ae-compositor`)**:
  - Viewport-distance and scroll-velocity tile prioritization, predictive pre-rasterization ahead of scroll, zero checkerboarding.
  - Scroll, pinch-zoom, native-feel spring/rubber-band momentum physics, transform/opacity/filter/scroll-driven animations run entirely off the main thread.
- **OS Delegated Compositing & Overlays**:
  - Alpha-transparent `HostSurface` support across platforms (for native OS vibrancy, Mica/Acrylic, and translucent host shells).
  - macOS: `CALayer` + `IOSurface` delegated compositing + direct VideoToolbox hardware video planes.
  - Windows: DirectComposition + DXGI swap chains/overlays.
  - Linux: Wayland subsurfaces + DMABUF overlays.
  - Android: `SurfaceControl` hardware overlays.
- **End-to-End Color & HDR**: CSS Color 4/5 working spaces, wide gamut (Display P3, Rec. 2020), FP16/RGB10A2 render targets, HDR images (including ISO 21496-1 Gain Maps) & HDR video (PQ/HLG), `dynamic-range-limit`, Apple EDR, pure-Rust ICC management (`moxcms`).
- **Frame Scheduling**: Display-locked VSync / VRR / ProMotion begin-frame signals (up to 120–240 Hz) with a deadline scheduler that defers non-critical main-thread work before ever dropping a frame.
- **Native SVG**: Styled, animated, laid out, hit-tested, and painted natively through `ae-style`/`ae-layout`/`ae-paint` — never delegated to an external SVG library.

---

## 14. JavaScript Engine and Unified Optimizing Compiler

### 4-Tier Execution Pipeline (`ae-js-*`, `ae-jit-*`, `ae-codegen`)

| Tier | Design | Precedent |
| --- | --- | --- |
| **Tier 0: Bytecode Interpreter** | Register-based bytecode; threaded dispatch generated from the shared operation definition (`ae-opspec`, planned; not a separate `ae-jit-masm` interpreter) into tuned arm64 and x86-64 dispatch; polymorphic inline caches and type feedback active from invocation #1; tuned for No-JIT mode *(current `main` uses a Rust match loop without ICs)* | V8 Ignition, JSC LLInt/offlineasm, SpiderMonkey Baseline Interpreter |
| **Tier 1: Baseline Template JIT** | Direct single-pass bytecode-to-machine-code template compiler, zero IR, compiles in microseconds, shares exact interpreter frame layout for instant OSR | V8 Sparkplug, SpiderMonkey Baseline, JSC Baseline |
| **Tier 2: Fast Optimizing SSA JIT** | SSA CFG built from IC feedback snapshots, speculative inlining, unboxing, representation selection, fast linear-scan regalloc, concurrent off-thread compilation | V8 Maglev, SpiderMonkey Warp, JSC DFG |
| **Tier 3: Peak Optimizing Compiler (`ae-codegen`)** | High-level JS SSA IR (escape analysis, allocation sinking, scalar replacement, LICM, store-to-load forwarding, SMT-verified bounds-check elimination, **WebIDL DOMJIT inlining**, **JS↔Wasm cross-boundary inlining**) lowered into the **shared e-graph + SMT-verified ISLE + SSA/graph-coloring regalloc backend** tuned for arm64 wide decode & x86-64 AVX2/AVX-512 | V8 Turboshaft, JSC FTL/B3, Cranelift aegraphs unified |

### Value Representation, Object Model, and Startup

- **Hybrid Value Encoding**:
  - Registers & stack frames use **64-bit NaN-boxed `JsValue`** (unboxed IEEE-754 `f64`, inline 32-bit `i32`, booleans, null/undefined, symbols, and tagged pointers — zero heap allocation for floating-point math).
  - In-heap object fields & object arrays store **shift-by-3 compressed 32-bit pointers** inside the 32 GB heap cage (half memory bandwidth, 8x V8's 4 GB limit), alongside shape-specialized unboxed `f64`/`i32` slots.
- **Hidden Classes & Arrays**: Transition-tree shapes with slack tracking, inline & out-of-line slots, unboxed double/int fields by shape, specialized packed/holey array element kinds (`PACKED_SMI`, `PACKED_DOUBLE`, `PACKED_ELEMENTS`, `HOLEY_*`, `TYPED_ARRAY`).
- **Inline Caches & DOMJIT**: Monomorphic, polymorphic, and megamorphic ICs with a shared stub cache; WebIDL metadata lets Tier 2/3 inline DOM getters, setters, `node.firstChild`, `classList`, and event/attribute hot paths into 1–3 instructions.
- **Bidirectional OSR & Deopt**: Seamless tier-up (including loop OSR) and deoptimization across all 4 tiers with Lean-modeled exact frame reconstruction.
- **Instant Startup**: Lazy preparse + off-thread streaming parser for scripts/modules + content-hashed bytecode/baseline cache + CoW `mmap` startup heap snapshot for initial Realm and builtins (< 2 ms Realm startup).
- **Complete Language & Web-Compat Coverage**:
  - Full ECMA-262 (all Stage 4 features + Explicit Resource Management, Iterator Helpers, Float16Array, ShadowRealm, Decorators) AND **100% of Annex B web compatibility** (`__proto__`, HTML-like JS comments, sloppy block-function hoisting, `RegExp.$1–$9`, `escape`/`unescape`, `substr`, and `document.all` `IsHTMLDDA` internal slot). *(Pending owner decision: Decorators and ShadowRealm are Stage 2.7 in TC39 tables, not Stage 4; proposal is to keep the code hidden from pages by default and exclude them from parity counts until approved.)*
  - Full ECMA-402 (`Intl` via `ICU4X`) and `Temporal` (via `temporal_rs`).
  - **Dual-Engine Regex (`ae-regex`)**: JIT-compiled backtracking engine (irregexp-class) paired with a formally proven equivalent **linear-time NFA/DFA automaton** automatically selected for eligible patterns to eliminate catastrophic backtracking (ReDoS).

---

## 15. WebAssembly Engine (`ae-wasm`)

- **3-Tier Execution Sharing `ae-codegen`**:
  1. **In-place bytecode interpreter** (JSC IPInt-style) for zero-latency startup.
  2. **Single-pass baseline compiler** (Liftoff/BBQ-style) for instant warm-up.
  3. **Peak optimizing tier on `ae-codegen`** (shared e-graph + SMT-verified ISLE + regalloc backend; Cranelift serves as differential oracle and optional early bootstrap during bring-up). Sharing `ae-codegen` unlocks **zero-cost JS↔Wasm and Wasm↔DOM cross-inlining** with unified GC safepoints and stack maps.
- **Full Proposal Coverage**: Wasm GC (allocating directly in the unified `ae-gc` heap with zero JS↔Wasm copying), Reference Types, Typed Function References, SIMD & Relaxed SIMD, Threads & Atomics, Exception Handling (`exnref`), Tail Calls, Memory64, Multi-Memory, Extended Constant Expressions, Branch Hinting, JS String Builtins, JSPI, Stack Switching, and Component Model support.
- **Memory Safety & Speed**: Guard-region 64-bit linear memories + SMT-verified bounds-check elimination + speculative index masking + streaming compilation + cross-worker compiled module sharing.

---

## 16. Media, Images, Graphics, WebNN, and Built-in PDF

- **Media Pipeline (`ae-media`)**:
  - Pure-Rust Vest-verified demuxers for MP4/ISOBMFF, WebM/Matroska, and Ogg inside the per-site decoder process, plus MSE, ManagedMediaSource, and WebCodecs.
  - **Hardware decode & encode first**: VideoToolbox (macOS/iOS), Media Foundation + D3D11/D3D12 (Windows), VA-API/V4L2 (Linux), MediaCodec (Android), delivering zero-copy frames directly to OS hardware video overlays.
  - **Sandboxed software fallback**: `rav1d` (pure-Rust AV1 with SIMD), pure-Rust Opus/Vorbis/FLAC/AAC/MP3, HDR PQ/HLG metadata preserved end-to-end; any optional legacy H.264/HEVC/VP9 software decoder confined in a Fil-C + dedicated sandboxed decoder process.
  - Native shadow-DOM `<video>`/`<audio>` player controls, WebVTT/TTML captions, Picture-in-Picture, Document PiP, and Media Capabilities API.
- **Audio (`ae-audio`)**:
  - Real-time priority Web Audio graph + `AudioWorklet`, outputting via CoreAudio, WASAPI, and PipeWire/ALSA, with Media Session integration.
  - **Embedder Read-Only Audio Tap**: Zero-copy PCM audio tap exposed cleanly through `ae-embed` for embedder features such as on-device speech recognition / live captions, accessibility, or audio capture.
- **WebRTC (`ae-webrtc`)**:
  - Pure-Rust memory-safe ICE, DTLS, SRTP, SCTP data channels, adaptive jitter buffer, congestion control (GCC/BBR), simulcast, SVC, and WebRTC Encoded Transform (Insertable Streams), continuously differential-tested against `libwebrtc`.
- **EME / DRM**: ClearKey built in by default; full sandboxed CDM process architecture implemented with zero host-state access so licensed commercial CDMs (Widevine/FairPlay) plug in cleanly once executed.
- **Images (`ae-codec`, 100% Pure Rust, Vest-verified containers)**:
  - PNG + APNG (`image-png`), JPEG (`zune-jpeg`) + **ISO 21496-1 Ultra HDR Gain Maps**, WebP (static + animated), AVIF (`rav1d` + HDR), **JPEG XL (JXL)**, GIF, ICO, BMP, and SVG-as-image. Progressive/streaming decode directly off the main thread.
- **Graphics & On-Device ML (`ae-gpu`, `ae-webnn`)**:
  - **Canvas 2D & `OffscreenCanvas`**: Accelerated on `ae-raster` (GPU + deterministic CPU path), full HDR/P3 support.
  - **WebGL 1 & 2**: Translated directly onto `ae-gpu`'s Metal/Vulkan HAL with GLSL shaders validated and lowered via `ae-shader` inside the sandboxed GPU process.
  - **WebGPU**: Full W3C WebGPU spec implemented directly in `ae-gpu` + `ae-shader` over bare-metal Metal 3/4 and Vulkan 1.3 baseline / 1.4 fast path, including `shader-f16`, subgroups, and zero-copy external video texture import (`IOSurface` / `DMABUF`).
  - **WebNN (`ae-webnn`)**: Full W3C Web Neural Network API backed by CoreML / BNNS / Metal Performance Shaders on Apple Silicon, DirectML on Windows, and Vulkan/ONNX on Linux.
- **Built-in Safe PDF Viewer & Vector Print Engine (`ae-pdf`)**:
  - Pure-Rust sandboxed PDF parser and renderer (Vest-verified container parsing, `ae-raster` rendering) with text selection, form filling, annotations, accessibility tree, and direct semantic extraction for agents.
  - Print & Save-as-PDF feeds directly from `ae-layout`'s native page fragmentation engine into a crisp vector PDF emitter (selectable text/fonts, native vector paths, links/bookmarks preserved).

---

## 17. Platform APIs and Un-Nerfed WebExtensions

- **Workers & Worklets (`ae-workers`)**: Dedicated, Shared, and Service Workers (navigation preload, static routing, background sync, push, notifications — all partitioned), Module Workers, and Paint/Audio/Animation/Layout Worklets.
- **Pure-Rust MVCC Storage Engine (`ae-storage`)**:
  - Custom pure-safe-Rust transactional MVCC B-tree store (`#![forbid(unsafe_code)]`, zero C SQLite attack surface, native Structured Clone binary layout, secondary index cursors, blob store, benchmarked against SQLite as speed/correctness oracle).
  - Native **Copy-on-Write (CoW) ephemeral overlays** — powering instant zero-copy page forking and speculative sandboxes without mutating real partition storage.
  - Implements IndexedDB, Cache API, Web Storage, Storage Buckets, StorageManager quota/persistence, OPFS (including synchronous access handles in workers), and the File System Access API.
- **Full Platform & Device APIs (Zero Nerfs)**:
  - Unified permission broker in `ae-kernel` (Permissions API, Permissions Policy, User Activation) delegating prompts and lasting grants to the embedder.
  - Full WebAuthn / Passkeys (native OS authenticator), FedCM, Credential Management, WebCrypto (including Ed25519, X25519, ChaCha20-Poly1305, and post-quantum curves via `aws-lc-rs`).
  - Full device & system APIs behind explicit user/embedder permission prompts: Geolocation, Camera & Microphone, Screen Capture, Clipboard (async read/write HTML/image/text), File System Access, WebHID, WebUSB, Web Serial, Web Bluetooth, WebMIDI, Gamepad, Screen Wake Lock, Window Management, EyeDropper, Web Share, Badging, Streams, Compression Streams, Web Locks, BroadcastChannel, Performance/Event Timing, and Reporting API.
- **First-Class Un-Nerfed WebExtensions Engine (`ae-extensions`)**:
  - Supports **Manifest V3 AND full un-nerfed Manifest V2 blocking `webRequest`** (no artificial `declarativeNetRequest` rule-count caps, full blocking request/header/response filtering, event or persistent background workers).
  - Full **Native Messaging Host** protocol (required for password managers such as 1Password/KeePassXC and local developer bridges).
  - Full `chrome.*` / `browser.*` API compatibility (`tabs`, `windows`, `scripting`, `storage`, `cookies`, `webRequest`, `declarativeNetRequest`, `webNavigation`, `sidePanel`, `action`, `contextMenus`, `commands`, `downloads`, `alarms`, `debugger`, `runtime`, `identity`, `permissions`).
  - Isolated per-extension host process, `ISOLATED` and `MAIN` content-script JS worlds, CRX/XPI verification, and per-partition extension scoping.

---

## 18. Editing, Selection, Input, Forms, and IME

- **Forms & Native-Quality Shadow-DOM Controls**: Complete HTML form semantics, Constraint Validation API, form-associated custom elements, customizable `<select>` (`appearance: base-select`), `<input>` (all types including date/time/color/range/file), `<datalist>`, `<meter>`, `<progress>`, `<details>/<summary>`, and embedder autofill/password-extension hooks.
- **Editing & Selection**: Complete `Range`, `StaticRange`, `Selection` (including `getComposedRanges` across Shadow DOM), `contenteditable`, `beforeinput`/`input` with `getTargetRanges()`, `execCommand` web-compat subset, and the modern **`EditContext` API**.
- **Native OS Input & IME**:
  - Full OS IME bridge (`NSTextInputClient` on macOS including accent popups & CJK composition, TSF on Windows, `text-input-v3`/IBus on Linux) with exact candidate-window positioning from the `FragmentTree`.
  - Pointer Events, Touch Events, Keyboard Lock, Pointer Lock, trackpad/wheel momentum & pinch-zoom gestures, OS Drag-and-Drop (`DataTransfer` + external file drag in/out), Find-in-Page with `::target-text` & Scroll-to-Text-Fragment (`#:~:text=`), and OS spellcheck/grammar hooks.

---

## 19. Accessibility (`ae-a11y`)

- Computed directly inside the renderer from DOM + computed style + `FragmentTree` following HTML-AAM, Core-AAM, SVG-AAM, ARIA 1.2/1.3, and AccName 1.2.
- Incremental tree diffs serialized to `ae-kernel` and bridged through **owned native OS adapters** directly to `NSAccessibility` (macOS) and `AT-SPI` (Linux) — with clean trait boundaries for future UI Automation (Windows) and Android Accessibility — removing toolkit abstraction limits on rich `contenteditable` text ranges, math/table semantics, and OOPIF stitching.
- Full text-range, caret, selection, live-region, and focus synchronization across arbitrary OOPIF hierarchies.
- Zero runtime cost when inactive; same-frame updates whenever an assistive technology or agent session is attached.
- Single canonical source of truth shared directly with `ae-agent`.

---

## 20. DevTools, Automation, and Observability (`ae-devtools`)

- **Protocols**:
  - Full **CDP** server covering every domain used by Puppeteer, Playwright, and Chrome DevTools.
  - Complete **WebDriver BiDi** as the native modern automation protocol + WebDriver Classic for Selenium.
- **Aux Engine Native DevTools UI**:
  - Ships Aux Engine's own clean-room DevTools web UI (`devtools-ui/`, rendered directly by Aux Engine itself over CDP/BiDi, linted with Oxlint + `anti-slop`) — zero Google Chrome DevTools code.
  - Full standard panels (Elements, Styles, Console, Sources with JS/Wasm breakpoints, Network, Storage, Performance, Memory) PLUS first-class **Aux Engine Native Inspector Panels**: Fragment Tree inspector, Style Invalidation graph, Dual-Region Unified GC Heap/Retainer visualizer, 4-Tier JIT/ISLE IR & Deopt viewer, and Agent Semantic Tree & Provenance inspector.
- **Tracing**: Unified multi-process **Perfetto** trace export recording every thread, IPC hop, GC phase, style/layout pass, JIT compile, and GPU frame on one synchronized clock.
- **External Automation vs Embedder-Authorized Agent Distinction**:
  - External WebDriver / Playwright / CDP automation sessions follow standard WebDriver signaling (`navigator.webdriver = true`, optional ephemeral partition, visible indicator).
  - Embedder-authorized native `ae-agent` sessions operating on live user sessions do **not** artificially inject `navigator.webdriver = true` or degrade browsing behavior.

---

## 21. Standalone Embedding SDK and Reference Shells (`ae-embed`, `ae-shell`, `ae-shell-headless`)

Aux Engine is a **pure standalone engine** with zero assumptions about any specific browser UI. Embedders link only against `ae-embed` (Rust), `libaux_engine` (versioned C ABI), or auto-generated idiomatic bindings for **Swift**, **Kotlin/JNI**, **Python**, and **TypeScript/Node**.

```rust
// ae-embed: canonical standalone embedding API (Rust; C ABI + Swift/Kotlin/Python/TS generated)
pub struct Engine;            // one per host process; owns kernel, process pool, spare renderers
pub struct StoragePartition;  // lightweight cookie/storage/cache/extension partition (persistent or ephemeral)
pub struct WebView;           // one tab or frame tree; renders into any host-owned or offscreen surface
pub struct AgentSession;      // native structured semantic + action + snapshot interface

impl Engine {
    pub fn new(config: EngineConfig) -> Result<Engine>;
    pub fn partition(&self, spec: PartitionSpec) -> Result<StoragePartition>;
    pub fn extensions(&self) -> &ExtensionManager;
}

impl StoragePartition {
    pub fn create_view(&self, surface: HostSurface, delegate: Box<dyn ViewDelegate>) -> Result<WebView>;
    pub fn set_appearance(&self, cfg: AppearanceConfig); // theme accent, auto-dark, transparency
    pub fn clear_data(&self, what: DataKinds, since: Timestamp) -> Result<()>;
}

impl WebView {
    pub fn navigate(&self, req: NavigationRequest) -> NavigationId;
    pub fn evaluate(&self, world: ScriptWorld, source: &str) -> Future<JsValue>;
    pub fn fork_ephemeral(&self) -> Future<Result<WebView>>;                 // < 10 ms CoW fork
    pub fn serialize_state(&self) -> Future<Result<PageSnapshotBlob>>;       // cold snapshot/restore
    pub fn restore_state(&self, blob: PageSnapshotBlob) -> Future<Result<()>>;
    pub fn semantic_tree(&self, opts: TreeOptions) -> Future<SemanticTree>;  // outline/diff/provenance
    pub fn read_page(&self, opts: ReadOptions) -> Future<StructuredPage>;    // clean extraction
    pub fn perform(&self, action: AgentAction) -> Future<ActionResult>;      // quiescence + diff
    pub fn atomic_snapshot(&self, opts: SnapshotOptions) -> Future<AtomicSnapshot>;
    pub fn attach_audio_tap(&self, sink: Box<dyn AudioTap>) -> Result<TapGuard>;
    pub fn devtools_endpoint(&self) -> DevToolsEndpoint;                     // CDP + BiDi
}

pub trait ViewDelegate {
    fn on_navigation(&self, ev: NavigationEvent) -> NavigationDecision;
    fn on_url_reputation(&self, req: ReputationCheck) -> ReputationDecision; // optional Safe Browsing hook
    fn on_permission(&self, req: PermissionRequest) -> PermissionDecision;
    fn on_auth_challenge(&self, req: AuthChallenge) -> AuthDecision;
    fn on_download(&self, d: DownloadRequest) -> DownloadDecision;
    fn on_new_window(&self, req: NewWindowRequest) -> Option<WebView>;
    fn on_context_menu(&self, req: ContextMenuRequest);
    fn on_find_result(&self, res: FindResult);
    fn on_crash(&self, info: CrashInfo);
}
// HostSurface accepts macOS CALayer/IOSurface, Windows HWND/DirectComposition, Linux Wayland surface,
// Android Surface, or headless GPU/CPU offscreen targets (all alpha-capable for translucent shells).
```

### First-Party Standalone Shells

- **`ae-shell`**: Minimal, clean, native reference browser built purely on `ae-embed` (tabs, address bar, devtools, extension loader, downloads, profiles) used for daily-driver dogfooding, manual QA, and real-world top-sites verification across macOS, Linux, and Windows.
- **`ae-shell-headless`**: High-density standalone headless binary and RPC/CDP/BiDi server for CI, WPT/Test262 runners, perf labs, and cloud-scale AI agent fleets.

---

## 22. Agent-Native Engine Features (`ae-agent`)

Agent capabilities are first-class engine primitives rather than bolted-on JavaScript injections or brittle sleep loops:

1. **Identical Headed & Headless Engine**: Headless mode runs the exact same engine, layout, and compositor (GPU or deterministic CPU raster) with zero window-server requirement, supporting 100+ concurrent lightweight sessions sharing kernel/network/GPU brokers at a fraction of Chromium's RAM.
2. **Sub-Millisecond Semantic Tree, Budgeted Outlines, & Structural Diffs**:
   - Built directly over `ae-a11y` + `ae-layout`'s `FragmentTree` (zero JS injection, zero DOM serialization lag).
   - Assigns generation-stamped stable `NodeRef` IDs across DOM mutations.
   - Supports **budgeted outline mode**: automatically prioritizes main content and open dialogs while collapsing verbose peripheral subtrees behind `[expand=<ref>]` handles.
   - Supports **`diff(since_revision)`**: returns only what changed since the previous observation, explicitly separating in-viewport and out-of-viewport changes.
   - Supports **`read_page()`**: native clean structured text/table/link extraction directly from DOM + layout + PDF engine.
3. **Engine-Native Action Execution & True Quiescence**:
   - Actions (`click`, `double_click`, `type`, `fill`, `select`, `scroll`, `drag`, `hover`, `key`) target `NodeRef`s directly.
   - Automatically scrolls targets into view, verifies hit-test visibility/occlusion (detecting intercepting overlays), executes real input events, and awaits **true engine quiescence** (microtasks, layout, pending network fetches, and active transitions settled) — finishing in tens of milliseconds instead of blind 1-second sleeps — and returns the exact post-action structural diff.
4. **Atomic Visual + Semantic Snapshots**: Captures semantic tree, exact bounding boxes, and rendered pixels from the **exact same composited frame** (with optional compositor-drawn Set-of-Mark overlays), eliminating visual-vs-DOM race conditions.
5. **Zero-Copy Copy-on-Write Page Forking & Cold Snapshot/Restore**:
   - `fork_ephemeral()` snapshots a live page's unified GC heap, DOM, and storage handle onto an ephemeral CoW storage overlay in **< 10 ms**, letting agents explore speculative branches in parallel headless views without mutating real cookies, forms, or IndexedDB.
   - `serialize_state()` / `restore_state()` persists and restores warm VM + DOM + partition snapshots for sub-millisecond cold starts in cloud agent clusters and instant browser session restore.
6. **Deep Content Provenance & Indirect Prompt-Injection Defense**:
   - Every semantic node carries origin, frame ID, and trust tier (`embedder` vs `first_party` vs `third_party_iframe` vs `user_editable`).
   - Directly inspects real computed style, `FragmentTree` bounds, and paint visibility to tag adversarial hidden text (zero opacity, off-screen positioning, micro-font, background-color camouflage, clipped overflow, `aria-hidden` mismatches) as structured provenance metadata — protecting agents from prompt-injection traps without ever censoring what an explicit caller asks to inspect.
7. **Native WebMCP Support**: Discovers and exposes W3C WebMCP page-declared structured tools directly through `AgentSession` alongside the semantic tree.
8. **Deterministic Mode & Bit-Identical Record/Replay**:
   - Deterministic mode enables virtual time, seeded RNG/crypto (deterministic mode only), pinned fonts/locale, frozen animation clock, and the bit-identical CPU rasterizer.
   - Record/replay captures network bytes, input events, timers, storage reads, and nondeterministic boundaries inside `ae-kernel`, replaying entire browsing or agent sessions bit-identically for debugging and regression suites.
9. **Embedder-Configurable Resource Budgets**: Per-session CPU, memory, network, and wall-clock budgets enforced cleanly by `ae-kernel` (generous defaults, never silently capping host workloads).

---

## 23. Performance, Memory, and Energy Engineering

- **Dedicated Pinned Perf Lab**: Runs on pinned Apple Silicon, Linux (x86-64/arm64), and Windows hardware on every merge: Speedometer 3.x, JetStream 3, MotionMark 1.3, WebGPU/Wasm benchmarks, replayed top-sites LCP/INP/CLS corpus, 120 Hz scroll corpus, 10/50/200-tab memory corpus, agent-loop latency suite, and hardware power/energy measurement.
- **Noise-Aware Regression Blocking**: Any regression beyond measured hardware noise bands blocks the merge automatically.
- **Speedometer 3 & Real-App Hot-Path Budget**:
  - `HTMLFastPathParser` for `innerHTML` / `DOMParser`.
  - DOMJIT direct-field inlining for DOM reads/writes.
  - Cache-line-dense SoA style invalidation + style-sharing cache.
  - `ConstraintSpace`-keyed fragment reuse + tight relayout boundaries.
  - Cached display items per unchanged layout box.
  - Long tasks exceeding the frame budget emit automatic Perfetto attribution traces and fail corpus perf tests.
- **Release Optimization**: Profile-Guided Optimization (PGO), Thin/Full LTO, BOLT/Propeller post-link code layout where supported, and runtime-dispatched SIMD (ARM64 NEON/SVE/SME, x86-64 AVX2/AVX-512).
- **Memory & Startup Mastery**:
  - Pre-warmed spare renderer pool (< 5 ms site launch).
  - CoW shared read-only mappings across all renderers (JS heap snapshot, precompiled UA stylesheet, ICU4X data blob, `mmap`'d system fonts, compiled bytecode/Wasm caches).
  - Built-in per-process memory profiler/dump tool, purge-on-pressure for decoded image/tile caches, background-tab GC compaction with `madvise` page return, and state-preserving tab hibernation.
- **Energy Efficiency**: Aggressive timer coalescing and throttling for occluded/background tabs, hardware video decode + OS overlay planes, OS delegated compositing, and continuous wattage tracking in the perf lab.

---

## 24. Testing, Differential Oracles, and Fuzzing

**All core test runners, differential oracles, and fuzz harnesses are built and active in M0 — before feature implementation begins.**

- **Conformance Suites**:
  - WPT in CI on every OS, `wpt.fyi` output format, per-directory regression gate, audited `wpt-exclusions.toml`.
  - Test262 run in Tier 0, Tier 1, Tier 2, and Tier 3 forced on, including Annex B.
  - `html5lib-tests`, WHATWG URL, WHATWG Encoding, Quirks Mode, Wasm spec suite, WebExtensions compatibility suite (WPT WebExtensions + uBlock Origin, 1Password + Native Messaging, React DevTools, Vimium), and public agent benchmarks (WebArena, Mind2Web, determinism replay suite).
- **Continuous 24/7 Fuzz Farm**:
  - **Fuzzilli** for JS & Wasm (differential across all 4 tiers + against V8, JSC, SpiderMonkey).
  - **Domato-class grammar fuzzer** for DOM, CSS, Layout, Fragmentation, Editing, SVG, Canvas, WebGL/WebGPU.
  - **Schema-generated structure-aware IPC fuzzers** for every `ae-ipc-schema` interface.
  - **`cargo-fuzz`** targets for every parser and decoder (HTML, CSS, URL, XML, XSLT, PDF, PNG, JPEG, WebP, AVIF, JXL, WOFF2, OpenType, MP4, WebM, Ogg, WebRTC).
- **Automated Differential Oracles**:
  - Render top-sites and synthetic edge-case corpora across Aux Engine, Chromium, and Gecko; automatically diff rendered pixels, layout fragment geometry, accessibility trees, and network/CORS decisions.
  - Differential-test JS semantics against V8/JSC/SpiderMonkey and WebRTC against `libwebrtc`.
  - Every observed discrepancy is treated as a bug until an explicit spec citation proves Aux Engine is spec-exact and the other engine is wrong.
- **Sanitizers, Proofs, & Crash Triage**:
  - ASan, TSan, MSan, HWASan on Tier 1/2 crates; Miri (strict provenance) & Loom; Verus, Kani, Lean 4, SMT ISLE verifier, and CHERI purecap provenance canary.
  - Automated crash deduplication, test-case minimization, and commit bisection.
- **External Red Team & Bug Bounty**: Independent security audit and public bug bounty before 1.0 daily-driver certification.

---

## 25. Own vs Reuse Matrix

| Component | Decision | Basis / Oracle | Why |
| --- | --- | --- | --- |
| Spec codegen (`ae-specgen`) | Own | W3C `webref`, WHATWG specs | Generates HTML/CSS/WebIDL/AAM tables directly from specs |
| HTML tokenizer, tree builder, fast-path | Own | `html5ever`, Blink fast-path as oracles | SIMD scanning, speculative preload, fast `innerHTML`, shaped to our SoA DOM |
| CSS parser & value system | Own | `cssparser`, `webref` as oracles | Direct compilation into our style structs and Typed OM |
| Style engine | Own | Stylo architecture & oracle | Runs directly on our Dual-Region SoA DOM tables |
| Layout & fragmentation | Own | Blink LayoutNG, Servo, Taffy | Core differentiator; native `BreakToken` fragmentation across all contexts |
| Text layout | Own | Parley | Tightly coupled to flat `InlineItems` and `FragmentTree` |
| Text shaping | Reuse | `HarfRust` | Tracks HarfBuzz, shares `read-fonts` with `Skrifa` |
| Font parsing & scaling | Reuse | `Skrifa` & `read-fonts` | Production in Chrome (replaced FreeType), pure Rust |
| Unicode, bidi, segmentation, Intl | Reuse | `ICU4X` | Spec-tracked, data-driven, pure Rust |
| Temporal | Reuse | `temporal_rs` | Production Temporal engine in Chrome/V8 and Boa |
| Encodings | Reuse | `encoding_rs` | Firefox production, WHATWG exact, SIMD |
| URL | Own | `rust-url`, `Ada` as oracles | Hot path + Verus formal verification target |
| XML & XSLT 1.0 | Own | `roxmltree`, `libxslt` as oracles | 100% safe Rust, eliminates `libxslt` CVE class without nerfing XSLT |
| Hybrid GPU vector renderer | Own (clean-room) | Vello sparse-strips & WebRender as oracles | From-scratch unified IR: instanced UI batches + sparse-strip/compute paths + deterministic CPU |
| GPU HAL & shader compiler | Own (clean-room) | `wgpu` & `naga` as differential oracles | Bare-metal Metal 3/4 & Vulkan 1.3 baseline / 1.4 fast path + own WGSL/GLSL → MSL/SPIR-V lowering (`ae-shader`), zero wrapper tax |
| Color management | Reuse | `moxcms` | Pure-Rust SIMD ICC + wide-gamut/HDR color pipelines |
| Compositor | Own | WebRender, Blink cc, Firefox APZ | Off-main-thread scroll/animation, delegated OS layers, alpha surfaces |
| Unified GC & Heap Sandbox | Own | Immix/LXR, `gc-arena`, Nova, V8 Sandbox | Dual-region 32 GB cage, compile-time rooting, unified JS/DOM/Wasm GC |
| JavaScript engine | Own | V8, JSC, SpiderMonkey, Nova | Unified heap, NaN-boxed + compressed slots, DOMJIT inlining |
| Optimizing compiler backend (`ae-codegen`) | Own (Cranelift-inspired) | V8 Turboshaft, JSC B3, Cranelift aegraphs/ISLE | Shared JS Tier 3 + Wasm Tier 2 backend -> zero-cost JS↔Wasm cross-inlining |
| Wasm interpreter & baseline | Own | JSC IPInt/BBQ, V8 Liftoff | Shared frames, unified Wasm GC heap, fast JS interop |
| Wasm optimizing tier | Own (`ae-codegen`, Cranelift oracle) | Cranelift / Wasmtime as oracle | Unified backend with JS Tier 3 for cross-boundary inlining |
| Regex engine | Own | V8 irregexp + linear engine | Full ECMAScript semantics + JIT + proven-equivalent `O(n)` engine |
| TLS & WebCrypto primitives | Reuse | `rustls` + `aws-lc-rs` + `rustls-platform-verifier` | Memory-safe TLS, formally verified constant-time asm, hybrid PQ default |
| QUIC | Reuse | `quinn` | Mature Rust QUIC with 0-RTT, migration, ECN, GSO/GRO |
| HTTP/2 & HTTP/3 framing | Own (clean-room) | `h2` & `h3` as oracles | From-scratch RFC 9218 priorities, Extended CONNECT, WebTransport, zero-copy streaming |
| Fetch, cache, cookies, CORS, ORB | Own | Fetch, RFC 9111, RFC 6265bis | Core browser security & storage partitioning semantics |
| DNS | Reuse | `hickory-dns` | DoH, DoT, DoQ, HTTPS/SVCB records |
| Storage engine | Own (pure Rust MVCC) | SQLite & `redb` as oracles | Zero C surface, native Structured Clone layout, CoW overlays for forking |
| Image decoders | Reuse/own (100% pure Rust) | `image-png`, `zune-jpeg`, `image-webp`, `rav1d`, JPEG XL (evaluate `jxl-rs` before `jxl-oxide`) | Vest-verified containers + PNG/JPEG/HDR Gain Maps/WebP/AVIF/JXL/GIF/ICO/BMP |
| Video/audio codecs | OS hardware first + sandboxed Rust fallback | VideoToolbox, Media Foundation, VA-API, MediaCodec, `rav1d`, `symphonia` | Hardware decode/overlay power win; pure-Rust demux/AV1/audio; Fil-C isolation if any C fallback |
| WebRTC | Own | `libwebrtc` as differential oracle | Memory-safe Interop core |
| WebNN | Own | CoreML/BNNS/MPS, DirectML, Vulkan | Native hardware-accelerated in-browser AI |
| PDF viewer & vector print | Own | `hayro`/`krilla`/PDFium as oracles | Pure-Rust sandboxed PDF + vector pagination + agent text extraction |
| WebExtensions engine | Own | Chromium & Firefox WebExtensions | Un-nerfed MV3 + MV2 blocking `webRequest` + Native Messaging |
| Accessibility OS adapters | Own (clean-room) | `NSAccessibility` & `AT-SPI` specs | Full browser ARIA, rich `contenteditable` text ranges, and OOPIF stitching without toolkit caps |
| DevTools frontend | Own (clean-room) | CDP & BiDi specs | Fast native Aux Engine DevTools UI (zero Chrome DevTools code) + engine-native inspectors |

Reused crates are vendored, pinned, audited via `cargo-vet`/`cargo-deny`, fuzzed continuously, and upstreamed with fixes.

---

## 26. Crate Map

| Crate | Owns | Core Dependencies |
| --- | --- | --- |
| `ae-base` | Arenas, atoms, interned strings, small vectors, provenance-safe utilities, tracing | none |
| `ae-specgen` | Build-time generator from `webref`/WHATWG/W3C specs (HTML/CSS/WebIDL/AAM) | `ae-base` |
| `ae-ipc-schema` | IPC IDL compiler emitting Rust types, Vest-verified decoders, and fuzz targets | `ae-base` |
| `ae-ipc` | Channels, sealed SHM rings, OS handle passing, unforgeable capability tokens | `ae-ipc-schema` |
| `ae-sandbox` | Per-OS sandbox profiles, process launcher, pre-warmed spare renderer pool | `ae-ipc` |
| `ae-kernel` | Browser broker: navigation, storage partitions, permissions, OOPIF router, history, spare pool | `ae-ipc`, `ae-sandbox` |
| `ae-renderer` | Sandboxed per-site/per-origin renderer process host entry point | `ae-ipc`, `ae-sandbox` |
| `ae-url`, `ae-encoding` | Formally verified WHATWG URL & encoding glue | `ae-base`, `encoding_rs`, `icu4x` |
| `ae-net` | Fetch, HTTP/1.1, clean-room HTTP/2 & HTTP/3 framing, QUIC, TLS, DNS, ORB, cache, cookies, proxies | `ae-url`, `rustls`, `quinn`, `hickory-dns` |
| `ae-storage-kv` | Pure-Rust transactional MVCC B-tree store with CoW overlays | `ae-base` |
| `ae-storage` | IndexedDB, Cache API, OPFS, Web Storage, Storage Buckets, quota | `ae-ipc`, `ae-storage-kv` |
| `ae-gc` | Dual-region unified heap, 32 GB cage, External Pointer Table, SATB collector, `Gc<'gc, T>` | `ae-base` |
| `ae-js-syntax` | Streaming lexer, lazy preparser, parser, scope analysis, early errors | `ae-base` |
| `ae-js-bytecode` | Register bytecode compiler, format, content-hashed cache | `ae-js-syntax` |
| `ae-js-vm` | NaN-boxed `JsValue`, shapes, ICs, interpreter, builtins, Annex B, Realm snapshots | `ae-gc`, `ae-js-bytecode`, `icu4x`, `temporal_rs` |
| `ae-jit-masm` | Portable macro-assembler DSL & arm64/x86-64 code emitters | `ae-base` |
| `ae-codegen` | Unified e-graph optimizer, SMT-verified ISLE lowering, SSA regalloc, deopt/GC stackmaps | `ae-jit-masm` |
| `ae-jit` | Tier 1 baseline, Tier 2 fast SSA optimizer, Tier 3 JS lowering to `ae-codegen`, OSR/deopt | `ae-js-vm`, `ae-codegen` |
| `ae-regex` | Backtracking JIT + proven-equivalent linear NFA/DFA regex engine | `ae-jit-masm` |
| `ae-wasm` | Validator, IPInt interpreter, baseline, `ae-codegen` peak tier, Wasm GC, threads, JSPI | `ae-gc`, `ae-codegen` |
| `ae-webidl` | WebIDL parser, cell/binding codegen, DOMJIT intrinsic descriptors | `ae-specgen`, `ae-js-vm` |
| `ae-html` | Spec-generated HTML5 tokenizer, tree builder, preload scanner, `HTMLFastPathParser`, Quirks | `ae-specgen` |
| `ae-xml`, `ae-xslt` | Streaming XML/XHTML parser & pure-safe-Rust XSLT 1.0 / XPath 1.0 engine | `ae-base` |
| `ae-css` | CSS Syntax 3, generated typed values, compiled Selectors 4, stylesheets | `ae-specgen` |
| `ae-runtime` | WHATWG Event Loop, task queues, microtasks, rendering loop, `WindowProxy`, BFCache | `ae-js-vm`, `ae-ipc` |
| `ae-dom` | Dual-region SoA DOM, Shadow DOM, Custom Elements, events, forms, editing, IME, SVG/MathML DOM | `ae-gc`, `ae-webidl`, `ae-html`, `ae-runtime` |
| `ae-style` | Parallel restyle, invalidation sets, `:has`, container queries, animations, Auto Dark Mode | `ae-css`, `ae-dom` |
| `ae-render-tree` | Cascade over a whole document: one computed style per element, plus pseudo-element styles | `ae-dom`, `ae-css`, `ae-style` |
| `ae-text` | Font DB, fallback, HarfRust shaping, Skrifa metrics, ICU4X bidi/breaking, optimal line breaker | `harfrust`, `skrifa`, `icu4x` |
| `ae-layout` | LayoutNG `ConstraintSpace`/`ExclusionSpace`/`BreakToken`/`FragmentTree`, all formatting contexts | `ae-style`, `ae-text` |
| `ae-paint` | PaintNG display lists, cached items, property trees, hit-testing | `ae-layout` |
| `ae-shader` | Clean-room WGSL/GLSL validator and compiler emitting MSL & SPIR-V | `ae-base` |
| `ae-raster` | Clean-room hybrid GPU (instanced batches + sparse-strip/compute) + deterministic CPU raster, glyph atlas | `ae-gpu`, `moxcms` |
| `ae-compositor` | Layer tree, tiling, off-main-thread scroll/animations, OS delegated layers, VRR scheduler | `ae-raster`, `ae-ipc` |
| `ae-gpu` | GPU process, bare-metal Metal 3/4 & Vulkan 1.3 baseline / 1.4 fast path HAL, WebGPU & WebGL validation, hardware overlays | `ae-shader`, `ae-ipc` |
| `ae-webgpu` | WebGPU limits, validation, error scopes, and compute WGSL checks | `ae-gpu`, `ae-shader` |
| `ae-webnn` | W3C WebNN API backed by CoreML/BNNS/MPS, DirectML, Vulkan | `ae-gpu`, `ae-ipc` |
| `ae-codec` | Per-site decoder process: Vest-verified PNG/JPEG/HDR/WebP/AVIF/JXL/WOFF2/media demux/fallback | `ae-ipc`, `rav1d`, `image-png`, `zune-jpeg` |
| `ae-media` | Media element pipeline, MSE, WebCodecs, hardware decode/encode, A/V sync, captions, PiP | `ae-codec`, `ae-gpu` |
| `ae-audio` | Real-time audio process, Web Audio, `AudioWorklet`, capture, embedder PCM tap | `ae-ipc` |
| `ae-webrtc` | Pure-Rust ICE, DTLS, SRTP, SCTP, jitter buffer, congestion control, simulcast | `ae-net`, `ae-media` |
| `ae-pdf` | Pure-Rust sandboxed PDF viewer + vector PDF print generator | `ae-layout`, `ae-raster` |
| `ae-workers` | Dedicated, shared, service workers, worklets | `ae-runtime`, `ae-net` |
| `ae-extensions` | Un-nerfed MV3 + MV2 blocking `webRequest`, Native Messaging, isolated extension host | `ae-kernel`, `ae-dom`, `ae-net` |
| `ae-a11y` | Accessibility tree, AccName/AAM, OOPIF stitching, owned native `NSAccessibility` & `AT-SPI` adapters | `ae-dom`, `ae-layout` |
| `ae-devtools` | CDP server, WebDriver BiDi & Classic, Perfetto tracing, owned native Aux Engine DevTools UI | `ae-kernel`, `ae-a11y` |
| `ae-agent` | Semantic tree, outline/diff, quiescence actor, atomic snapshots, CoW fork, provenance, WebMCP, replay | `ae-a11y`, `ae-devtools`, `ae-storage` |
| `ae-browser` | Browser runtime on top of the kernel: views, partitions, network loads, renderer children, and the embedding contract types | `ae-kernel`, `ae-net` |
| `ae-embed` | Stable standalone Rust embedding SDK, C ABI, Swift/Kotlin/Python/TS bindings; the only engine crate an app names | `ae-browser`, `ae-kernel`, `ae-agent`, `ae-extensions` |
| `ae-embed-ffi` | Exported C ABI symbols for `libaux_engine` | `ae-base`, `ae-embed` |
| `ae-appkit` | Native macOS window for the headed shell | `ae-embed` |
| `ae-shell` | Minimal standalone headed reference browser for daily-driver QA and dogfooding | `ae-embed` |
| `ae-shell-headless` | High-density standalone headless CLI/server for CI, perf labs, and agent fleets | `ae-embed` |
| `ae-testing` | WPT, Test262, html5lib, Wasm, differential Chromium/Gecko/V8 oracles, fuzz drivers, perf client | all |

---

## 27. Parallel AI-Fleet Build Order and Milestone Gates

Designed for **massive parallel execution**: once M0 locks core interfaces, codegen, and automated oracles, the milestones that depend only on M0 (M1 and M5) start at once, and later milestones fan out along the graph below. M6 also has an M0 edge, but waits for M2.

```mermaid
flowchart TD
  m0["M0 Foundations, Contracts & Oracles"]
  m1["M1 Static Docs & Text"]
  m2["M2 Unified GC, JS VM & DOM"]
  m3["M3 Interactive, Editing & Compositor"]
  m4["M4 Full Modern Layout & Fragmentation"]
  m5["M5 Strict Isolation, Partitions & Extensions"]
  m6["M6 4-Tier JIT & Unified ae-codegen"]
  m7["M7 Platform, Pure-Rust Storage & Workers"]
  m8["M8 Media, WebRTC, WebGPU, WebNN & PDF"]
  m9["M9 Complete WebAssembly + JS-Wasm Inlining"]
  m10["M10 Accessibility & DevTools"]
  m11["M11 Standalone SDK & Reference Shell"]
  m12["M12 Agent-Native Superpowers"]
  m13["M13 Formal Closure, Red Team & North-Star Gate"]

  m0 --> m1
  m0 --> m5
  m0 --> m6
  m1 --> m2
  m1 --> m4
  m2 --> m3
  m2 --> m6
  m2 --> m7
  m3 --> m8
  m3 --> m10
  m6 --> m9
  m5 --> m11
  m10 --> m11
  m10 --> m12
  m7 --> m12
  m4 --> m13
  m7 --> m13
  m8 --> m13
  m9 --> m13
  m11 --> m13
  m12 --> m13
```

1. **M0 — Foundations, Contracts, & Live Oracles**
   Workspace, `ae-base`, `ae-specgen`, `ae-ipc-schema` (with Vest decoder & fuzz codegen), `ae-ipc`, `ae-sandbox`, `ae-testing`, unsafe ledger ratchet, CI perf lab, WPT/Test262/html5lib runners, differential Chromium/Gecko/V8 harnesses, and fuzz farm live from day one.
   *Gate*: Empty sandboxed renderer + pre-warmed spare pool launches on every target OS; IPC schema round-trip proofs pass; WPT/Test262/fuzz smoke CI green.
2. **M1 — Static Documents, Styling, & Hybrid Raster**
   `ae-url` (Verus-verified), `ae-encoding`, `ae-net` basics, `ae-html`, `ae-xml`/`ae-xslt`, `ae-css`, `ae-style`, block/inline layout, `ae-text`, `ae-paint`, `ae-raster` (CPU + GPU).
   *Gate*: 100% `html5lib-tests`, URL, Encoding, Quirks tests; CSS2 reftests at or above best shipping engine; GPU vs CPU raster delta <= 1 LSB.
3. **M2 — Dual-Region Unified GC, JS VM, Event Loop, & DOM**
   `ae-gc` (32 GB cage, SATB concurrent marking, `Gc<'gc, T>`), `ae-js-syntax`, `ae-js-bytecode`, `ae-js-vm` (Tier 0 assembly interpreter + Annex B + Intl + Temporal), `ae-webidl`, `ae-runtime` (Event Loop), `ae-dom`.
   *Gate*: Test262 >= 99.5% in Tier 0 interpreter (100% Stage 4 + Annex B); WPT `/dom` and `/html/webappapis` at or above best shipping engine.
4. **M3 — Interactive, Forms, Editing, IME, & Off-Main-Thread Compositor**
   Forms, Shadow DOM controls, `contenteditable`/`EditContext`, Selection/Range, OS IME (`NSTextInputClient`/TSF/IBus), drag/drop, clipboard, `ae-compositor` with off-main-thread scroll/animations and OS delegated surfaces.
   *Gate*: WPT `/editing`, `/selection`, `/html/semantics/forms` at or above best shipping engine; zero dropped frames at 120 Hz on scroll corpus.
5. **M4 — Full Modern Layout, Fragmentation, & Parallel Style**
   Parallel Stylo-class restyle, `:has`, `@scope`, container queries, anchor positioning, Auto Dark Mode, Flex, Grid + Subgrid + Grid Lanes, Tables, Multicol, Ruby, MathML Core, native SVG, logical writing modes, unified `BreakToken` fragmentation.
   *Gate*: Every `/css/*` WPT directory (including `/css/css-break`) strictly at or above best shipping engine.
6. **M5 — Strict Isolation, Lightweight Partitions, & Un-Nerfed WebExtensions**
   Site-per-process, OOPIF hit-test/focus/scroll/selection/print coordination, per-site decoder process, network/storage partitioning, all OS sandboxes, `ae-extensions` (MV3 + MV2 blocking `webRequest` + Native Messaging).
   *Gate*: Cross-site leak suite clean; WPT WebExtensions suite + 1Password (with Native Messaging), uBlock Origin (MV2 & MV3), React DevTools, and Vimium pass automated suites.
7. **M6 — 4-Tier JIT & Unified `ae-codegen`**
   Tier 1 baseline, Tier 2 fast SSA optimizer, `ae-codegen` (e-graph + SMT-verified ISLE + regalloc), Tier 3 JS optimizer + DOMJIT inlining, `ae-regex` JIT + proven linear engine, Lean-modeled OSR/deopt, Spectre bounds-check masking.
   *Gate*: Speedometer 3.x and JetStream 3 strictly beat the fastest shipping engine; Test262 >= 99.8% across all 4 tiers; Fuzzilli + differential fuzzing clean.
8. **M7 — Platform APIs, Pure-Rust Storage, & Workers**
   `ae-storage-kv` (MVCC + CoW overlays), `ae-storage` (IndexedDB, OPFS, Cache API, File System Access), `ae-workers` (Dedicated/Shared/Service Workers, Worklets), Navigation API, BFCache, Speculation Rules prerender, full device APIs, WebAuthn, FedCM, WebCrypto.
   *Gate*: WPT `/IndexedDB`, `/service-workers`, `/streams`, `/navigation-api`, `/webauthn`, `/WebCryptoAPI` at or above best shipping engine; IndexedDB throughput beats Chromium.
9. **M8 — Media, Images, Graphics, WebRTC, WebNN, & Built-in PDF**
   `ae-codec` (Vest-verified pure-Rust PNG/JPEG+HDR/WebP/AVIF/JXL), `ae-media` (hardware decode/encode + `rav1d` + MSE + WebCodecs), `ae-audio` (Web Audio + embedder PCM tap), `ae-webrtc`, Canvas 2D, WebGL 1/2, WebGPU, `ae-webnn`, `ae-pdf` (viewer + vector PDF print).
   *Gate*: MotionMark 1.3 strictly beats fastest shipping engine; WPT `/webrtc`, `/webgpu`, `/webnn`, `/webcodecs`, `/2dcontext` at or above best shipping engine; hardware video overlay active on macOS and Linux.
10. **M9 — Complete WebAssembly + JS↔Wasm Cross-Inlining**
    `ae-wasm` IPInt + baseline + `ae-codegen` peak tier with JS↔Wasm cross-inlining, Wasm GC on unified heap, SIMD/relaxed SIMD, threads, exceptions, tail calls, memory64, JSPI, Component Model.
    *Gate*: 100% Wasm spec suite & WPT `/wasm`; beats shipping engines on Wasm GC & JS↔Wasm interop benchmarks.
11. **M10 — Accessibility & DevTools**
    `ae-a11y` (owned `NSAccessibility` & `AT-SPI` adapters + OOPIF stitching), `ae-devtools` (CDP + WebDriver BiDi + Classic + owned native Aux Engine DevTools UI + Perfetto traces).
    *Gate*: 100% WPT `accname`/`wai-aria`/`html-aam`; Puppeteer & Playwright test suites green over CDP and BiDi; VoiceOver (macOS) and Orca (Linux) task suites pass.
12. **M11 — Standalone Embedding SDK & Reference Shells**
    `ae-embed` Rust crate, versioned C ABI, generated Swift/Kotlin/Python/TypeScript bindings, standalone `ae-shell` headed browser, and `ae-shell-headless` CLI/server.
    *Gate*: Top-100 web-app daily-driver suite passes end-to-end in `ae-shell` on macOS (primary) and Linux (secondary); cold start < 150 ms; RSS <= 70% of Chromium.
13. **M12 — Agent-Native Superpowers**
    `ae-agent`: sub-ms semantic tree + budgeted outline + structural diffs, true-quiescence action engine, atomic visual+semantic snapshots, < 10 ms CoW `fork_ephemeral`, cold snapshot/restore, adversarial hidden-text provenance tagging, WebMCP, deterministic mode & bit-identical record/replay.
    *Gate*: Recorded browsing/agent sessions replay 100% bit-identically; agent loop latency & task success decisively beat Chromium + CDP on WebArena / Mind2Web.
14. **M13 — Formal Closure, Red Team, & North-Star Graduation**
    Close every formal proof target (Verus, Kani, Vest, Lean 4, SMT ISLE, CHERI provenance canary), ratchet unsafe ledger to its floor, pass independent external red-team & bug bounty, verify every north-star target simultaneously on one WPT revision and one perf lab run.
    *Gate*: **Definition of Done** — every Section 1 north-star row is green simultaneously, and `ae-shell` passes full standalone daily-driver certification.

---

## 28. Locked Product Decisions

All product decisions are finalized:

| Decision | Locked Specification |
| --- | --- |
| **Engine name & scope** | **Aux Engine** (`ae-*` crate prefix), 100% standalone and embedder-agnostic |
| **Ownership model** | **Clean-Room Engine**: zero forked codebases, zero Google DevTools UI, bare-metal Metal/Vulkan HAL + own WGSL/GLSL compiler (`ae-shader`), clean-room rasterizer & H2/H3, own OS a11y bridges; reuse only narrow pure-Rust leaf standards (`rustls`/`aws-lc-rs`, `ICU4X`, `encoding_rs`, `temporal_rs`, `HarfRust`, `Skrifa`, `quinn`, `hickory-dns`, `moxcms`, pure-Rust media/image decoders) |
| **Engineering philosophy** | Maximum capability, zero artificial nerfs: full device APIs behind permission prompts, pure-safe-Rust XSLT 1.0 enabled, un-nerfed WebExtensions (MV3 + MV2 blocking `webRequest` + Native Messaging), embedder-authorized `ae-agent` without forced `navigator.webdriver` degradation |
| **Target platforms** | **1. macOS** (Apple Silicon arm64 primary), **2. Linux** (x86-64 & arm64). Clean cross-platform abstractions so Windows, iOS (`BrowserEngineKit`), and Android plug in cleanly later |
| **License** | MIT |
| **DRM / EME** | ClearKey built in by default; full sandboxed CDM process architecture implemented so commercial CDMs (Widevine/FairPlay) plug in cleanly once licensed |
| **User-Agent & Client Hints** | Chromium-compatible `User-Agent` by default for zero site breakage, with `"AuxEngine"` brand in `Sec-CH-UA` Client Hints (plus global and per-site override API) |
| **Release cadence** | Two-week release train with a 24-hour security fix path |
| **Telemetry** | **Off by default** across standalone shells (strictly opt-in, privacy-safe only) |
| **Safe Browsing** | Clean optional `UrlReputationDelegate` + built-in OHTTP hash-prefix client; **off by default** in core and `ae-shell`, zero hardcoded third-party vendor, never hard-blocks user overrides |

---

## 29. Master Execution Protocol for AI Build Agents

```text
You are an autonomous engineering agent building Aux Engine (crates: ae-*), a standalone from-scratch Rust web engine.
This document (SPEC.md) is the canonical contract. Every section and table row is binding.

Non-Negotiable Rules:
1. Build according to the M0–M13 dependency graph. Parallelize independent workstreams once M0 contracts lock; never declare a milestone complete until every CI gate for it passes.
2. Workspace defaults: #![forbid(unsafe_code)] with strict pointer-cast Clippy denials and nightly -D implicit_provenance_casts + Miri strict provenance. Unsafe is permitted ONLY in the named Tier 1 and Tier 2 crates, with a structured // SAFETY: proof, Miri/Loom/Kani/Verus coverage, and an explicit security/unsafe-ledger.toml entry. The unsafe count may only go down.
3. Zero stubs, zero shortcuts, zero gaming:
   - Never leave todo!(), unimplemented!(), or silent no-op fallbacks on reachable web-exposed paths.
   - Never unwrap()/expect() on untrusted network, IPC, parser, script, or media input.
   - Never hardcode test filenames, WPT URLs, benchmark names, or site-specific hacks to pass gates.
   - Every web feature requires a live non-test caller; a library-only checkpoint cannot be read as done.
4. Spec traceability: Every standards algorithm carries a structured doc comment citing its exact spec section (e.g., `/// Spec: WHATWG HTML §13.2.5.1`). Generate tables from canonical specs via ae-specgen wherever possible.
5. Ratchet-only CI: Every merge runs WPT, Test262 (all active tiers), html5lib/URL/Wasm suites, fuzz smoke set, formal proof checks, and the perf lab. Any regression in conformance, proofs, unsafe count, memory, or north-star benchmarks blocks the merge.
6. Independent verification: The agent that implements a subsystem never signs off on its own milestone gate. Separate adversarial verifier/fuzzer agents audit unsafe blocks, run differential oracles against Chromium/Gecko/V8/JSC, and attempt to break invariants.
7. Strict capability boundaries: All IPC goes through ae-ipc-schema (Vest-verified decoders, zero raw byte protocols). Renderers and decoders receive scoped capabilities, never ambient authority.
8. Dual-Region Unified Heap: DOM, JS, and Wasm GC share ae-gc (no refcounted web-exposed objects, no JS↔DOM wrappers); structural/style/layout data live in pinned dense SoA tables indexed by NodeSlot(u32).
9. Shared optimizing backend: JS Tier 3 and Wasm Tier 2 lower through ae-codegen so JS↔Wasm and Wasm↔DOM cross-inlining work natively.
10. Clean-room hybrid GPU + deterministic CPU raster: From-scratch instanced fast-path + sparse-strips/compute on bare-metal Metal 3/4 & Vulkan 1.3 baseline / 1.4 fast path (`ae-gpu` + `ae-shader`) validated <= 1 LSB against the bit-identical CPU reference rasterizer.
11. Zero artificial nerfs: Guard against untrusted web content, never restrict the user or embedder. Never add artificial caps, stripped APIs, or forced refusals without explicit owner approval.
12. Keep ae-embed standalone and embedder-agnostic; never couple core crates to any external browser shell. Break ae-embed only with a versioned migration note.
```

---

## 30. References

- [WPT results across engines, 29 Nov 2026](https://blitz.is/wpt/focus-areas/servo) (blitz.is)
- [Servo 0.8.0 and October in Servo](https://servo.org/blog/2026/11/25/october-in-servo/) (servo.org, Nov 2026)
- [Ladybird adopts Rust](https://ladybird.org/posts/adopting-rust/) (ladybird.org, Feb 2026)
- [Ladybird is now in alpha](https://ladybird.org/posts/alpha/) (ladybird.org, Nov 2026)
- [Vello renderers: CPU, GPU and compute](https://github.com/linebender/vello/) (github.com)
- [Blitz modular engine (Stylo, Taffy, Parley)](https://github.com/DioxusLabs/blitz) (github.com)
- [Chrome memory safety for fonts (Skrifa)](https://developer.chrome.com/blog/memory-safety-fonts) (developer.chrome.com)
- [HarfRust](https://github.com/harfbuzz/harfrust/) (github.com)
- [Rust PNG crate used by Chromium](https://blog.image-rs.org/2026/06/18/png-adoption.html) (blog.image-rs.org, Jun 2026)
- [V8 execution tiers](https://chromium.googlesource.com/v8/v8.git/+/main/docs/runtime/tiering.md) (chromium.googlesource.com)
- [The V8 Sandbox](https://v8.dev/blog/sandbox) (v8.dev)
- [How SpiderMonkey optimizes](https://firefox-source-docs.mozilla.org/js/how-we-optimize.html) (firefox-source-docs.mozilla.org)
- [Introducing JetStream 3](https://webkit.org/blog/17899/introducing-the-jetstream-3-benchmark-suite/) (webkit.org)
- [Nova JS engine architecture](https://github.com/trynova/nova/blob/main/ARCHITECTURE.md) (github.com)
- [Boa v0.22](https://github.com/boa-dev/boa/releases/tag/v0.22) (github.com)
- [Wasmtime Wasm proposal support](https://docs.wasmtime.dev/stability-wasm-proposals.html) (docs.wasmtime.dev)
- [Vest: verified parsing for Rust](https://www.usenix.org/conference/usenixsecurity25/presentation/cai-yi) (usenix.org)
- [Kani standard library verification](https://rustfoundation.org/media/how-the-rust-standard-library-verification-contest-scaled-past-manual-proof-engineering/) (rustfoundation.org)
- [Fil-C](https://fil-c.org/) (fil-c.org)
- [rustls defaults](https://docs.rs/rustls/latest/rustls/manual/_05_defaults/index.html) (docs.rs)
- [hyperium/h3](https://github.com/hyperium/h3/) (github.com)
- [WebDriver BiDi in Puppeteer](https://pptr.dev/webdriver-bidi) (pptr.dev)
- [Interop 2026](https://github.com/web-platform-tests/interop/blob/main/2026/README.md) (github.com)
- [AccessKit](https://github.com/AccessKit/accesskit/) (github.com)
- [Temporal in Chrome via temporal_rs](https://eurorust.eu/2026/talks/shipping-temporal-how-the-rust-ecosystem-built-chrome-s-newest-web-api/) (eurorust.eu)
- [W3C WebRef machine-readable specs](https://github.com/w3c/webref) (github.com)
