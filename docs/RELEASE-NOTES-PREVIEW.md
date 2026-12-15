# Aux Engine — Public Research Preview Release Notes

> **Target Revision**: Pre-release draft anchored on `main` @ `5609ce7a9` (`2026-12-15`). Metrics marked **TBD** will be filled strictly from verified final Wave 3 runs before final release tagging.

## Overview

Aux Engine (`ae-*`) is a standalone, clean-room Rust web engine built from scratch without embedding Chromium, Blink, Gecko, or WebKit. This **Public Research Preview** showcases:

- **End-to-end Rust engine pipeline**: HTML/CSS/SVG/JS parsing, style resolution, flexbox/grid/block/inline layout, clean-room display-list painting & CPU/GPU rasterization (`ae-raster`/`ae-paint`/`ae-gpu`), HTTP/1.1 + HTTP/2 networking (`ae-net`), custom bytecode VM + JIT + generational compacting GC (`ae-js-vm`, `ae-jit`, `ae-codegen`, `ae-gc`), and multi-process site isolation (`ae-kernel`, `ae-ipc`, `ae-sandbox`).
- **Native macOS Research Preview Browser (`Aux Engine Preview.app`)**: Apple Silicon (`arm64`) reference browser with Retina 2x engine chrome, multi-tab strip, native `NSMenu` bar, Find-in-Page, Zoom, OS clipboard, light/dark New Tab Page, per-tab `SharedSubresourceCache`, and reproducible `.dmg` packaging (`packaging/macos/`).
- **Headless & Differential Tooling**: `ae-shell-headless` CLI for script evaluation and URL/file PNG rendering, plus `tools/compat/` for Chromium differential scoring and RSS benchmarking.

---

## Verified Highlights (`main` @ `5609ce7a9`)

- **Tiered Memory Safety**: **44 of 54** workspace crates (plus `xtask`) enforce `#![forbid(unsafe_code)]` (Tier 0). The remaining **9** Tier 1/2 crates contain **156** individually audited `unsafe` lines (`cargo xtask ledger`: `0` violations, every block paired with a `// SAFETY:` proof; see [UNSAFE-FLOOR.md](security/UNSAFE-FLOOR.md)).
- **Workspace Verification**: `cargo xtask verify` passes all gates (**4,211 passed, 0 failed, 8 ignored** across **219** suites; `cargo-deny` clean; `oxlint` `0` warnings/errors across `37` files; fuzz targets check clean).
- **Cross-Platform CI & Miri**: GitHub Actions `CI` (`49484664139`) passed all 6 jobs (macOS arm64, Linux x86-64, Linux arm64, `Miri Strict Provenance`, and pinned corpus/oracle checks) and `Perf Lab` (`49494945265`) passed on all 3 platforms.
- **Standards & Compatibility**:
  - **52,336 / 52,336** runnable Test262 cases pass under the Tier 0 interpreter (`100.000%`); **1,050 / 1,328** distinct native JIT passes on the 9-directory CI subset.
  - **673 / 678** WPT CSS reftests pass (`672` pixel-identical, `0` regressions across `css-color`, `css-display`, `css-nesting`, `css-shadow`).
  - **Real-world Priority-20 (`wave2-priority-20-2026-12-15.json`)**: **13 / 20** meaningful desktop renders, **5 / 20** recognizably correct desktop (**6 / 20** narrow), **7 / 20** headlessly interaction-ready, **0** browser crashes (**Wave 3 re-sweep TBD**).
  - **100-site baseline (`baseline-100-clean-2026-12-15.json`)**: **53 / 100** meaningful desktop (**57 / 100** narrow), **22 / 100** recognizably correct desktop (**28 / 100** narrow), **0** crashes (**Wave 3 100-site re-sweep TBD**).
- **Performance & Memory Efficiency**:
  - `perf_lab --enforce`: **26.06 ms** cold start (150 ms budget), **0.14 ms** spare renderer assignment (5 ms budget), **0** dropped frames across `60 / 120 / 240 Hz`.
  - Peak RSS vs Chrome process tree (`perf-rss-wave2-2026-12-15.json`): **70.3 MB** (`10.1%` of Chrome) on `local-article`, **74.0 MB** (`10.6%`) on `live-example-com`, **367.1 MB** (`50.5%` of Chrome `726.5 MB`) on `live-withaux-com`, and **185.5–188.1 MB** for the native `Aux Engine Preview` window (`120 Hz`, `0` missed deadlines).

---

## Known Limitations & Security Posture

> **Research Preview Warning**: Aux Engine is experimental software. **Do not use it with sensitive credentials or untrusted high-risk browsing.** See [SECURITY.md](../SECURITY.md) and [REDTEAM-PACK.md](security/REDTEAM-PACK.md).

1. **Incomplete Security & Sandbox Boundaries**: While macOS Seatbelt and process isolation (`ae-kernel` / `ae-ipc` / `ae-sandbox`) are implemented, Linux namespaces/seccomp/Landlock remain partially modeled and an external red-team / 72-hour Fuzzilli security review has not yet completed (**TBD**).
2. **Real-World Web Compatibility Gaps**: Complex JS-heavy apps (`react.dev`, `notion.com`, `figma.com`, `reddit.com`, `youtube.com`) can hit incomplete DOM/Web APIs, JS parser edge cases, timeouts, or layout gaps. Inline `<svg>` / WOFF1 runtime wiring, `data:` URLs, `localStorage`/`document.cookie`/`MessageChannel`, and stylesheet-relative `url(../...)` fixes are in active pre-release development.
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

Aux Engine's core crates (`ae-raster`, `ae-gpu`, `ae-shader`, `ae-h2`/`ae-h3`, `ae-a11y`, `ae-js-vm`, `ae-layout`, `ae-style`, `ae-paint`) are clean-room Rust implementations written without incorporating code from Chromium/Blink, Gecko, or WebKit. External dependencies are audited with `cargo-deny` ([deny.toml](../deny.toml)), and third-party test corpora/fixtures retain their notices in [THIRD_PARTY.md](../THIRD_PARTY.md).

Development of Aux Engine and this Public Research Preview involved extensive AI-assisted software engineering (autonomous coding, verification, and differential compatibility agents) operating under strict repository invariants:
- Mechanical `#![forbid(unsafe_code)]` enforcement across Tier 0 crates and per-block `// SAFETY:` ledger ratchets (`security/unsafe-ledger.toml`)
- Continuous verification via `cargo xtask verify`, Miri strict provenance, fuzz harnesses, pinned WPT / Test262 / html5lib corpora, and live Chromium differential checks
- Explicit policy against hardcoded site-specific hacks, stubs, or unverified metric claims (see [AGENTS.md](../AGENTS.md) and [EVIDENCE-BUNDLE.md](EVIDENCE-BUNDLE.md)).
