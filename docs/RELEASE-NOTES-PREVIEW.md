# Aux Engine — Public Research Preview Release Notes

> **Dated record.** These notes describe the December 15, 2026 preview. For current results, read [STATUS.md](STATUS.md). Two of the limits below have changed since:
>
> - **Renderer boundary:** the sandboxed renderer now owns page state, input, selection, history, animation and drawing for the preview window ([evidence](../evidence/moonshot04/host-2-2026-12-21.md)). The host still keeps a copy of each page and runs its scripts there too at load and navigation, and the window draws from that copy when the renderer has no frame to show. Treat the boundary as incomplete.
> - **Import maps:** `<script type="importmap">` is implemented.

> **Target Revision**: Wave 5 Release Candidate on `main` (`2026-12-15`, including `7aa6eb7b3`, `c3e25adfa`, `a6238a15f`).

## Overview

Aux Engine (`ae-*`) is a standalone, clean-room Rust web engine built from scratch without embedding Chromium, Blink, Gecko, or WebKit. This **Public Research Preview** demonstrates:

- **End-to-end Rust engine pipeline**: HTML/CSS/SVG/JS parsing, style resolution, flexbox/grid/block/inline/table layout, clean-room display-list painting & CPU/GPU rasterization (`ae-raster`/`ae-paint`/`ae-gpu`), HTTP/1.1 + HTTP/2 networking (`ae-net`), custom bytecode VM + JIT + generational compacting GC (`ae-js-vm`, `ae-jit`, `ae-codegen`, `ae-gc`), and multi-process site isolation (`ae-kernel`, `ae-ipc`, `ae-sandbox`).
- **Native macOS Research Preview Browser (`Aux Engine Preview.app`)**: Apple Silicon (`arm64`) reference browser with 2x Retina chrome **and** native 2x Retina page rendering (`RenderOptions::device_scale`), multi-tab strip, native `NSMenu` bar, Find-in-Page, Zoom, OS clipboard, light/dark New Tab Page, per-tab `SharedSubresourceCache`, and standalone `.dmg` packaging (`packaging/macos/`).
- **Headless & Differential Tooling**: `ae-shell-headless` CLI for script evaluation, URL/file PNG rendering, and `--probe-interactions` telemetry, plus `tools/compat/` for Chromium differential scoring and RSS benchmarking.

---

## Verified Highlights

- **Tiered Memory Safety**: **44 of 54** `ae-*` crates (plus `xtask`, **45** total) enforce `#![forbid(unsafe_code)]` (Tier 0). The remaining **10** Tier 1/2 crates contain **185** individually audited `unsafe` lines (`cargo xtask ledger`: `0` violations, every block paired with a `// SAFETY:` proof; see [UNSAFE-FLOOR.md](security/UNSAFE-FLOOR.md) and [unsafe-ledger.toml](../security/unsafe-ledger.toml)).
- **Workspace Verification**: `cargo xtask verify` passes all gates on `6bcfca25e` (**4,260 passed, 0 failed, 8 ignored** across **220** suites; `cargo-deny` clean; `oxlint` `0` warnings/errors across `37` repo files; fuzz targets check clean).
- **Cross-Platform CI & Strict Provenance**: GitHub Actions `Verify` passes across `macOS arm64`, `Linux x86-64`, and `Linux arm64` (`49526268354`), `Perf Lab` passed 3/3 on `aec08e091` (`49523009760`), and `c3e25adfa` (`preview/miri-layout-cache`) merged the `.addr()` strict-provenance fix in `crates/ae-layout/src/cache.rs` with local nightly `-D implicit_provenance_casts` + `cargo +nightly miri test` (`ae-base` `4/4`, `ae-ipc-schema` `4/4`, `ae-testing` `117/117`, `xtask` `5/5`, `ae-layout` cache test `1/1`) verified green.
- **Standards & Framework Conformance**:
  - **52,336 / 52,336** runnable Test262 cases pass under the Tier 0 interpreter (`100.000%`); **1,050 / 1,328** distinct native JIT passes on the 9-directory CI subset (`1,320 / 1,320` 4-tier CI Test262 ratchet with 0 regressions).
  - **673 / 678** WPT CSS reftests pass (`672` pixel-identical, `0` regressions across `css-color`, `css-display`, `css-nesting`, `css-shadow`).
  - **Pinned Production Frameworks**: Real MIT production tests pass for `react@19.3.1` + `react-dom@19.3.1`, `vue@3.5.47`, and `svelte@5.61.1` (`ae-runtime` `production_frameworks` 3/3: initial mount, SSR hydration, events, keyed list updates, async `fetch()`, and `<form>` submission).
- **Real-World Web Compatibility (`wave5-100-2026-12-15.json`)**:
  - **43 / 100** recognizably correct desktop (**+21** over clean baseline `22/100`; **41 / 100** narrow, **36 / 100** both; **45.5** mean visual fidelity vs `34.0` baseline).
  - **66 / 100** meaningful desktop renders (`+13` vs clean baseline `53/100`; peaked **68 / 100** in Wave 4; **70 / 100** narrow, **65 / 100** both, `81/100` desktop PNGs).
  - **14 / 20** priority meaningful and **10 / 20** priority recognizably correct (`rust-lang.org` `75.6`, `apple.com` `69.8`, `withaux.com` `69.7`, `react.dev` `69.7`, `github.com/rust-lang/rust` `66.7`, `vercel.com` `64.2`, `stripe.com` `63.2`, `developer.mozilla.org` `60.6`, `news.ycombinator.com` `71.4`, `wikipedia.org` `59.5`).
  - **0** browser crashes across all 100 sites (`7` timeouts; `26 / 100` zero-error meaningful in Wave 5 vs `40/100` in Wave 4 / `43/100` in Wave 3; **5 / 5** controlled interaction fixtures passing Chrome journeys + Aux initial renders + `--probe-interactions`).
- **Performance, Memory & macOS Release Candidate Artifacts (`6bcfca25e`)**:
  - `perf_lab --enforce`: **26.06 ms** cold start (150 ms budget), **0.14 ms** spare renderer assignment (5 ms budget), **0** dropped frames across `60 / 120 / 240 Hz`.
  - **3.08x** style/layout speedup (`ae-style` / `ae-layout` `LayoutCache`): `live-withaux-com` warm median improved from `28.9 s` (`Wave 3`) to **12.47 s** (`perf-rss-wave5-2026-12-15.json`; `379.9 MB` RSS = `52.1%` of Chrome), `local-article` runs in **198 ms** (`70.6 MB`, `10.0%` Chrome), `live-example-com` in **558 ms** (`74.6 MB`, `10.7%` Chrome), and `500-op` stress passes `450/450` (`3,846 ops/s`) + `50/50` nav with `0` crashes.
  - **Native App (`/Volumes/1TB/aux-engine/out/Aux Engine Preview.app`, `34M`)**: `dev.auxengine.preview`, `codesign --verify --deep --strict` pass, `plutil -lint` OK, `120 Hz` `0` missed deadlines, `239.6–242.1 MB` max RSS at 2x Retina (`Aux Engine Preview` sha256 `3daee55d45ee57ce0dc08a18a322579e99ec71dc92d0972e4f7a19668fbcee3e`; `ae-renderer` sha256 `3972d522e5b53bc1d65ff135e286f6f28eb6cfc973ebcc4569fd1ba6e1d8f51d`).
  - **Installer DMG (`/Volumes/1TB/aux-engine/out/Aux-Engine-Preview.dmg`, `15M`)**: sha256 `2fbd8e35f107c66fde81f837e1c7dc8a7a81b08aa2a55a081a7d7c7e2abeb039`, `hdiutil verify` `VALID`, isolated launch `verify-standalone.sh` passed (`backing_scale=2`).
  - **Walkthrough & Showcase**: `/Volumes/1TB/aux-engine/out/aux-engine-preview-demo.mp4` (`3.7M`, `31.63s` `2240x1520` H.264 `30fps`, sha256 `d0d00ab123e27ab0d0a47b6a7b13ba605544a7f5c43145b5190db06c748e8e68`) and `12` Retina showcase PNGs under `/Volumes/1TB/aux-engine/out/showcase/`.

---

## Known Limitations & Security Posture

> **Research Preview Warning**: Aux Engine is experimental software. **Do NOT use it for sensitive or authenticated browsing (banking, credentials, personal accounts, or untrusted hostile websites).** See [SECURITY.md](../SECURITY.md) and [REDTEAM-PACK.md](security/REDTEAM-PACK.md).

### Security & Architecture Audit Summary
An independent release-candidate audit (`@verifier`, `6bcfca25e`, cumulative `47e5ce484..6bcfca25e`) **approved Aux Engine for Public Research Preview** with the following verified posture and disclosed experimental boundaries:
- **Verified**: `0` Chromium/Blink/WebKit/Gecko/WKWebView/Electron delegations; `0` site-specific hacks, stubs, or `.unwrap()`/`.expect()`/`panic!()` on untrusted input in added `src/` lines; `cargo xtask ledger` `0` violations across `55` crates (`45` Tier 0 at `0/0`, `10` Tier 1/2 at `185` total); `cargo deny check` clean; `ae-shell replay --surface headless --json` passes `8/8` isolation/BFCache/crash-recovery steps with macOS Seatbelt-enforced `ae-renderer` (`EPERM`/`EACCES` on `/etc/hosts`); CORS/forbidden-header checks, GC callback safepoint rooting, and bounded resource/JS fuel limits active.
- **Disclosed Experimental Boundaries**:
  1. **Host-process DOM/JS/raster execution alongside control-plane `ae-renderer` IPC**: While `ae-renderer` enforces macOS Seatbelt and `AssignSite` site-locking over IPC, active live-page DOM/JS/HTTP subresource loading and software rasterization in `ae-shell` currently execute inside the `ae-shell` host process rather than remoting untrusted page execution into `ae-renderer`.
  2. **Linux Sandbox Floor**: `ae-sandbox` enforces `PR_SET_NO_NEW_PRIVS` on Linux; full seccomp-BPF, Landlock, and namespace isolation in `linux_restrictions` remain staged rather than enforced at spawn time.
  3. **VM/JIT & External Audit**: `ae-js-vm`/`ae-codegen` are not hardened against speculative side-channels, preview `WebStorage`/`document.cookie` lack encrypted multi-profile isolation, and an external red-team / 72-hour Fuzzilli security audit has not yet run (**TBD**).

### Open Acceptance Targets & Platform Gaps
1. **Open 100-Site & Soak Targets**: This Research Preview achieves `66/100` meaningful (`68/100` Wave 4), `43/100` recognizable, `26/100` zero-error meaningful (`43/100` Wave 3) + `5/5` probes, and `0/20` strong (`>=80`) priority scores — below the long-term aspirational `95/100`, `85/100`, and `75/100` targets. A 2-hour continuous endurance soak has not yet run (**TBD**; 500-op stress passes with `0` crashes).
2. **Active Web-Platform Gaps**: Enabling `<script type="module">` exposed missing `<script type="importmap">` bare specifier support (`github.com`), module hydration fuel limits (`tailwindcss.com`), and SPA blanking (`vite.dev`/`lucide.dev`/`youtube.com`/`reddit.com`), alongside timeouts on `notion.com`/`figma.com`.
3. **JIT Coverage & Platform Scope**: Full-corpus Test262 native JIT execution (`ae-jit` / `ae-codegen`) is incomplete relative to Tier 0 interpreter parity. Native GUI windows target **macOS Apple Silicon (`arm64`)**; Linux provides headless CLI and Wayland replay plumbing without a desktop browser window.
4. **Media & Hardware APIs**: WebGL/WebGPU, WebRTC, and full audio/video playback are outside the Research Preview's web-compat scope.

---

## Reproducible Build, Verification & Packaging

### Prerequisites
- Rust pinned toolchain `1.99.0` via [rustup](https://rustup.rs/) (selected by [rust-toolchain.toml](../rust-toolchain.toml))
- Python 3.10+, Node.js 26, `pnpm 11.28.12`, and `cargo-deny` (`cargo install cargo-deny --locked`)

### Build & Verify Workspace
```sh
pnpm install --frozen-lockfile
node tools/ci/provision-corpora.ts --workspace-tests --corpora-root .corpora --out .corpora/report.json
cargo xtask verify
```

### Run Headless & Chromium Differential Checks
```sh
cargo run -p ae-shell-headless -- render --builtin-fonts crates/ae-shell-headless/tests/pages/block.html target/block.png
pnpm compat
```

### Build Native macOS `.app` and `.dmg` (`macOS arm64`)
```sh
./packaging/macos/build-dmg.sh
./packaging/macos/verify-standalone.sh
```
This builds release `ae-shell` and `ae-renderer`, packages `Aux Engine Preview.app` and `out/Aux-Engine-Preview.dmg`, and verifies the extracted standalone bundle outside the source tree (`plutil -lint`, `codesign --verify --deep --strict`, `hdiutil verify`, and native window launch).

---

## Clean-Room & AI-Assisted Engineering Disclosure

Aux Engine's core crates (`ae-raster`, `ae-gpu`, `ae-shader`, `ae-net`, `ae-a11y`, `ae-js-vm`, `ae-layout`, `ae-style`, `ae-paint`) are clean-room Rust implementations written without incorporating code from Chromium/Blink, Gecko, or WebKit. External dependencies are audited with `cargo-deny` ([deny.toml](../deny.toml)), and third-party test corpora/fixtures retain their notices in [THIRD_PARTY.md](../THIRD_PARTY.md).

Development of Aux Engine and this Public Research Preview involved extensive AI-assisted software engineering (autonomous coding, verification, and differential compatibility agents) operating under strict repository invariants:
- Mechanical `#![forbid(unsafe_code)]` enforcement across Tier 0 crates and per-block `// SAFETY:` ledger ratchets (`security/unsafe-ledger.toml`)
- Continuous verification via `cargo xtask verify`, Miri strict provenance, fuzz harnesses, pinned WPT / Test262 / html5lib corpora, and live Chromium differential checks
- Explicit policy against hardcoded site-specific hacks, stubs, or unverified metric claims (see [AGENTS.md](../AGENTS.md) and [EVIDENCE-BUNDLE.md](EVIDENCE-BUNDLE.md)).
