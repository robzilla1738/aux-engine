# Agent instructions • Start here

Execute the Moonshot 04 roadmap below. The goal is an engine and browser a person can use
instead of Chrome for everything, every day, and that then beats Chrome on conformance,
speed, memory and security. [SPEC.md](SPEC.md) stays the binding contract and its
[north-star targets](../SPEC.md#north-star-targets) stay the finish line. This document
orders the work and defines the gates. It does not lower any target.

Read `AGENTS.md`, `SPEC.md`, `docs/STATUS.md` and the latest evidence first. Record the
exact baseline SHA and the full-corpus numbers in Track G before changing engine code.
Every claim you make must come from a command another agent can rerun.

Three rules override everything else in this plan:

1. **Whole-corpus denominators.** Report against the full pinned corpus (all of WPT, all of
   Test262, the whole site corpus), never a selected directory. A test that cannot run
   counts as a failure. Never change a denominator, exclusion list, tolerance, timeout or
   budget to move a number.
2. **Real path or it does not count.** A feature is done when the sandboxed renderer child
   executes it for a live page in the shipping host, with process IDs and frame provenance.
   A crate with unit tests that no page reaches is not a feature.
3. **`main` is always green.** No commit lands without full `cargo xtask verify` and green
   CI on macOS arm64, Linux x86-64 and Linux arm64. One reviewable change per commit.

Fix causes in the engine. No site hacks, no user-agent special cases, no test-name checks.
When a site fails, find the missing or wrong standard behavior, fix it, and add the WPT or
a reduced test that would have caught it.

---

# Moonshot 04 • From research engine to Chrome replacement

## What Robert should be able to do

The plan is ordered by a dogfood ladder. Each rung is a thing a person does in the real
browser on a real account, with no fallback to another browser.

| Rung | Robert can | Proves |
| --- | --- | --- |
| L1 | Read the web: news, docs, Wikipedia, search, blogs, forums, at native scroll smoothness | Loading, layout, text, scrolling, navigation |
| L2 | Live in logged-in apps: GitHub, Gmail, Calendar, Slack, Discord, Linear, Notion, banking, shopping checkout | Cookies, storage, forms, autofill, passkeys, service workers, editing |
| L3 | Watch and talk: YouTube, Netflix, Spotify, Twitch, Meet, Zoom | Codecs, MSE, EME, WebRTC, capture, audio |
| L4 | Do heavy work: Google Docs and Sheets, Figma, VS Code for the Web, Photopea, Google Maps, WebGPU demos | Canvas, WebGL, WebGPU, Wasm, workers, IME, clipboard, performance |
| L5 | Set Aux as the default browser with their extensions, passwords and history, and not open Chrome for 30 consecutive days | Product completeness and reliability |
| L6 | Show Aux ahead of Chrome on WPT, Speedometer, JetStream, MotionMark, memory and energy on the same machine | The SPEC north-star targets |

Rungs overlap. Tracks below run in parallel from the start; the ladder decides which
failures get fixed first.

## Starting line

Measured at `c9ea729` plus the lint fixes on `claude/admiring-wright-celfdb`:

- The headless shell builds on Linux and renders live sites recognizably. Test262 tier 0,
  Wasm core, URL, Encoding and four CSS reftest directories are at or near 100 %.
- CI on `main` has been red since `bf724ff`. The last wave landed without
  `cargo xtask verify`.
- WPT is measured per selected directory with a static-file runner. There is no
  whole-corpus number.
- The parent still holds an in-process shadow document for 37 call sites.
- Network bodies are buffered, not streamed. Media, WebRTC, WebGPU and WebNN crates are
  models with unit tests, not working subsystems.
- `ae-ipc` shared memory hardcodes Darwin constants and is unverified on Linux.
- Page-load speed is far from a shipping browser, and compatibility runs depend on
  multi-second script budgets.

## Tracks

Each track has one owner, an outcome, and a gate. A gate is met only when a second agent
reproduces it from a clean checkout.

### G • Ground truth • the scoreboard everyone else works against

Do this first; every other track reads its priorities from it.

- Make `main` green on all three CI targets and require it for every merge.
- Run the **entire** pinned WPT tree with real `wptserve`, `testdriver` through WebDriver
  BiDi, reftests, crashtests and `.any.js` worker variants, in `wpt.fyi` format. Publish
  per-directory pass counts beside Chrome, Firefox and Safari on the same revision.
- Run all of Test262 with each JIT tier forced on, not only tier 0.
- Build the site corpus: the top 10,000 origins plus a hand-picked 300 app journeys
  (sign-in, compose, upload, checkout, edit, call), recorded for deterministic replay and
  also run live. Score against Chrome on the same machine.
- Build the pinned performance lab: Speedometer 3, JetStream 3, MotionMark 1.3, page-load
  replay (LCP, INP, CLS), memory at 10/50/200 tabs, energy.
- Generate `docs/STATUS.md` from CI artifacts. Hand-written numbers are removed.
- Rank every failure by how many tests and sites it blocks. That ranking is the work queue.

**Gate:** one dashboard, regenerated on every merge, showing every number above with its
SHA. Any regression blocks the merge.

### K • Process and security architecture

- Remove the shadow document: 37 call sites to 0. The parent never parses or touches page
  content.
- Split into the SPEC process taxonomy: browser, renderer per site, network, GPU, storage,
  and sandboxed utility processes for decoders and parsers of untrusted bytes.
- Full site isolation with out-of-process iframes, cross-process `postMessage`, focus,
  hit testing, scrolling, printing and accessibility across frame boundaries.
- Linux sandbox to the same strength as Seatbelt: namespaces, seccomp-bpf, Landlock. Fix
  and prove `ae-ipc` shared memory per platform; no hardcoded foreign constants.
- Spare renderer pool under 5 ms assignment; crash, hang and out-of-memory recovery per
  tab; memory-pressure tab discarding with state restore.
- Fuzz every IPC message from a compromised renderer. JIT hardening: W^X, constant
  blinding, control-flow integrity, pointer cage, Spectre mitigations.

**Gate:** a renderer given arbitrary code execution by a test hook cannot read another
site's data, files, or network. Proven by an escape test suite on macOS and Linux.

### N • Loading and networking

- Streaming everywhere: response bodies, the HTML parser, decoders and `fetch` streams.
  Nothing buffers a whole resource.
- Own HTTP/1.1, HTTP/2 and HTTP/3 with connection pooling, prioritization, 0-RTT, alt-svc,
  proxies, DoH, HSTS, certificate transparency and revocation.
- HTTP cache with partitioning, validation, `stale-while-revalidate`, and a code cache for
  compiled scripts and Wasm.
- Cookies (partitioned, SameSite, prefixes), CORS, CSP, COOP, COEP, CORP, ORB, mixed
  content, referrer policy, permissions policy, SRI, Fetch Metadata. All of WPT `fetch`,
  `cors`, `content-security-policy`, `cookies`, `referrer-policy`.
- Preload scanner, speculative parsing, resource hints, early hints, priority hints,
  speculation rules, back/forward cache for every eligible page.
- WebSocket, WebTransport, Server-Sent Events, Beacon, downloads with resume.

**Gate:** page-load replay beats Chrome on LCP at the median and p95; the listed WPT
directories match or exceed the best shipping engine.

### J • JavaScript and WebAssembly speed

- Hidden classes and inline caches on every property and call site; type feedback into all
  four tiers; on-stack replacement both ways; inlining, escape analysis, range and bounds
  elimination, loop optimizations in the top tier.
- Compile modules, async functions, generators, classes, `eval` and `with` natively. No
  language feature falls back to the interpreter permanently.
- Generational, concurrent, incremental, compacting GC with pause budgets under 1 ms on
  the main thread. Startup snapshots and lazy built-ins.
- Regex engine with a JIT and linear-time fallback. `Intl` and `Temporal` at full speed.
- Arm64 and x86-64 backends verified on real hardware. Wasm baseline and optimizing tiers,
  SIMD, threads, GC, exceptions, tail calls, memory64, JSPI, streaming compilation.
- Differential-fuzz every tier against tier 0 continuously.
- Break up `ae-js-vm/src/native.rs` (22k lines) and `lib.rs` (16k lines) into owned
  modules so parallel work stops colliding.

**Gate:** Test262 at 99.8 % or higher with every tier forced; JetStream 3 and Speedometer 3
above Chrome on the lab machine; zero tier disagreements in the fuzz farm.

### R • Style, layout, paint and compositing

- All of WPT `css/`: fragmentation and paged media, floats with `shape-outside`, subgrid,
  masonry, multi-column, tables, writing modes, bidi, ruby, `css-text` line breaking and
  hyphenation, container queries, `:has()`, cascade layers, scope, nesting, anchor
  positioning, view transitions, scroll-driven animations, scroll snap, overscroll,
  `content-visibility`, custom properties and `@property`, Houdini paint and layout.
- Incremental everything: style invalidation sets, dirty-bit layout, layout caching,
  display-list reuse, parallel style and layout across cores.
- GPU rasterization through `ae-gpu` on Metal and Vulkan with a compositor thread that
  scrolls, zooms and animates without the main thread. Zero dropped frames at 120 Hz.
- Text: system font matching and fallback on every platform, variable and color fonts,
  emoji, subpixel positioning, complex scripts, font loading API.
- Images and color: every web format, animated images, color management, HDR, wide gamut.
- SVG 2 complete, filters, masks, clip paths, blend modes, backdrop filters.
- Canvas 2D with GPU acceleration and `OffscreenCanvas`, WebGL 1 and 2, WebGPU complete
  with WGSL through `ae-shader`.
- Printing and print preview to PDF.

**Gate:** every `css/` directory at or above the best shipping engine; MotionMark 1.3
above Chrome; scroll and animation frame traces show zero drops on the interaction corpus.

### W • DOM, HTML and web platform APIs

- Generate every interface from `webref` IDL through `ae-webidl`. `idlharness` at 100 %
  for every specification in Baseline.
- HTML complete: forms and validation, every input type with native pickers, `<dialog>`,
  popover, `<details>`, `<select>` customization, lazy loading, navigation and history
  APIs, `window.open` and opener relationships, iframes and sandboxing, `document.write`.
- Editing: `contenteditable`, selection, `execCommand`, `beforeinput`, EditContext,
  spellcheck, IME on every platform, undo, drag and drop, clipboard with every format.
- Input: pointer, touch, wheel, keyboard, gamepad, pointer lock, fullscreen, focus
  navigation, scrolling and gestures identical to platform conventions.
- Custom elements, shadow DOM, declarative shadow roots, form-associated elements,
  observers (Intersection, Resize, Mutation, Performance), Web Animations.
- Device and system APIs: geolocation, notifications, push, permissions, file system
  access, share, wake lock, WebAuthn and passkeys, payment request, credential management,
  USB, HID, Serial, Bluetooth, MIDI, screen capture, speech, sensors.

**Gate:** 100 % of Interop focus areas and Baseline features; `dom/`, `html/`,
`editing/`, `selection/`, `uievents/`, `pointerevents/` at or above the best engine.

### S • Storage, workers and offline applications

- IndexedDB, Cache Storage, OPFS, `localStorage`, Storage Buckets, quota and eviction,
  all partitioned and durable across crashes, in the storage process.
- Dedicated, shared and service workers; worklets; `BroadcastChannel`, `MessageChannel`,
  structured clone and transfer for every type; Web Locks; background sync and fetch.
- Installable web apps with manifests, offline start, and push.

**Gate:** WPT `IndexedDB`, `service-workers`, `workers`, `fs`, `storage` at or above the
best engine; Gmail, Docs and Slack work offline and survive a forced kill.

### M • Media and real-time communication

- Demux and decode in sandboxed utility processes: H.264, HEVC, VP8, VP9, AV1, AAC, Opus,
  MP3, FLAC, Vorbis; MP4, WebM, Ogg, HLS. Hardware decode through VideoToolbox and VA-API
  with zero-copy to the compositor, plus safe software paths.
- `<video>` and `<audio>` with MSE, EME (ClearKey built in, commercial CDMs sandboxed),
  text tracks, picture-in-picture, media session, AirPlay and Cast.
- Web Audio with a real-time audio thread, AudioWorklet, WebCodecs, MediaRecorder.
- WebRTC end to end: ICE, STUN, TURN, DTLS, SRTP, SCTP data channels, congestion control,
  simulcast, SVC, echo cancellation, camera, microphone and screen capture.

**Gate:** L3 passes. YouTube 4K HDR plays without dropped frames; a one-hour multi-party
Meet and Zoom call holds audio and video sync; WPT `media-source`, `encrypted-media`,
`webrtc`, `webaudio`, `webcodecs` at or above the best engine.

### B • The browser people actually use

The engine stays embedder-agnostic. This track builds the product on the SDK through Rune
and keeps the AppKit reference host passing the same journeys.

- Tabs, windows, profiles, private browsing, session restore, history, bookmarks,
  downloads, find in page, zoom, reader mode, translation, full-page search suggestions.
- Password manager, autofill for addresses and cards, passkeys with platform
  authenticators, one-step import of everything from Chrome, Safari and Firefox.
- WebExtensions with MV2 and MV3 unrestricted: uBlock Origin, 1Password with native
  messaging, React DevTools, Vimium, Dark Reader, Bitwarden all working unmodified.
- DevTools at parity through CDP and BiDi: elements, console, sources with breakpoints,
  network, performance, memory, application. Playwright and Puppeteer drive Aux unmodified.
- Built-in PDF viewer, printing, screenshots, permissions UI, site settings, certificate
  viewer, optional reputation checks that never block a user override.
- Signed auto-update, crash reporting, and a security-patch pipeline that can ship a fix
  within hours. Telemetry stays off by default.

**Gate:** L5. Thirty consecutive days as the default browser with zero recorded fallbacks.

### A • Accessibility

- Platform trees on every host: NSAccessibility, AT-SPI2, UI Automation.
- Real assistive-technology task suites under VoiceOver, Orca, NVDA and Narrator,
  including across out-of-process iframes.
- Remove the 110 skipped and 14 unsupported rows from the static accessibility corpus.

**Gate:** 100 % of the five WPT accessibility suites with nothing skipped; every L1–L4
journey completable by keyboard and screen reader alone.

### P • Platforms

macOS arm64 and Linux (x86-64, arm64, Wayland and X11) first, at equal quality. Then
Windows (x86-64, arm64), Android, and iOS and iPadOS where the platform permits an
alternative engine. Each platform gets native windowing, input, IME, fonts, GPU, sandbox,
media decode and accessibility through the existing cross-platform traits. No platform is
done until Tracks G, K and B gates pass on it.

### X • Assurance

- Continuous fuzz farm over every parser, decoder, IPC endpoint, the JIT and the GC, with
  crashes filed and fixed before new feature work in that crate.
- Unsafe ledger only ratchets down. Re-audit the `ae-ipc` 1 → 21 increase and reduce it.
- Miri, sanitizers, Kani and Verus proofs on the GC, IPC framing, URL and pointer cage,
  run in CI, not recorded once.
- Independent red-team review and a public bug bounty before any stable release.

**Gate:** zero open memory-safety or sandbox-escape findings; 30 days of fuzzing with no
new crash classes.

### Y • Agent-native engine

Keep this ahead of every other engine; it is the differentiator.

- Semantic tree and diffs under 0.5 ms, event-driven quiescence with no fixed sleeps,
  copy-on-write page fork under 10 ms, bit-identical deterministic replay.
- All of it working across site-isolated frames and in the real browser, not only headless.

**Gate:** the SPEC agent targets, plus WebArena and Mind2Web scores above any
Chrome-driven agent using the same model.

## Dependencies

- **G gates everything.** No track claims progress without the dashboard.
- **K before B.** Product features build on real process isolation, not the shadow path.
- **N streaming and K utility processes before M.** Media needs both.
- **J and R performance work starts now** and runs for the whole plan; it is the longest
  pole and the largest gap.
- **W and S feed L2; M feeds L3; R graphics and J feed L4.**
- Tracks A, X and Y run continuously and block every rung's sign-off.

## Integration and reporting

- One integrator owns `main`, the SDK contracts and the dashboard. Workers own disjoint
  crates. One writer per shared file. One exclusive slot for performance measurement.
- Each merge: one purpose, full verify, green CI, tests added, spec sections cited.
- Each failure taken from the queue is closed with the root cause, the fix, and the test
  that now guards it.
- After each integrated milestone report: the SHA, what Robert can now do on the ladder,
  dashboard deltas, every gate that failed or was not measured, and the next assignments.
- Reduce every timing budget that was raised to pass a run (script, module and settle
  budgets) back to its original value by making the engine faster. Track them on the
  dashboard until they are gone.
- If something is blocked, record the exact blocker and keep the rest moving. Never report
  a gate as met because it could not be run.
