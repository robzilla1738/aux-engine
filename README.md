# Aux Engine (Public Research Preview)

Aux Engine (`ae-*`) is an experimental, standalone, clean-room web engine written in Rust — built without embedding Chromium/Blink, Gecko, or WebKit. Evaluate JavaScript, render web pages headlessly, run Chromium differential compatibility suites, launch the native Apple Silicon browser (`Aux Engine Preview.app`), or embed a web view with the [Rust SDK](crates/ae-embed/).

> **Experimental Research Preview**: Aux Engine is under active development and is **NOT suitable for sensitive or authenticated browsing** (banking, credentials, personal accounts, or untrusted hostile sites). See [SECURITY.md](SECURITY.md), [RELEASE-NOTES-PREVIEW.md](docs/RELEASE-NOTES-PREVIEW.md), and [COMPATIBILITY-MATRIX.md](docs/COMPATIBILITY-MATRIX.md).

## Research Preview Snapshot

See [RESEARCH-PREVIEW-STATUS.md](docs/RESEARCH-PREVIEW-STATUS.md) and [COMPATIBILITY-MATRIX.md](docs/COMPATIBILITY-MATRIX.md) for live tracked metrics (`main` @ `b87ca40f3`, Wave 5):

- **Memory Safety Architecture**: `44 / 54` `ae-*` crates (plus `xtask`, `45` total) enforce `#![forbid(unsafe_code)]` (Tier 0); `185` audited `unsafe` sites across `10` Tier 1/2 crates (`cargo xtask ledger`: `0` violations, [UNSAFE-FLOOR.md](docs/security/UNSAFE-FLOOR.md), [unsafe-ledger.toml](security/unsafe-ledger.toml)).
- **Verification & Miri**: `cargo xtask verify` passes **4,260** workspace tests (`0` failed, `8` ignored across `220` suites), `cargo-deny`, `oxlint` (`0/0` across `37` repo files), and fuzz target checks; CI `Verify` passes across `macOS arm64`, `Linux x86-64`, and `Linux arm64` (note: CI `49526268354` `Miri Strict Provenance` flagged 4 `.addr()` casts in `crates/ae-layout/src/cache.rs`, tracked in `preview/miri-layout-cache`).
- **Standards & Real-Site Baseline**: **52,336 / 52,336** runnable Test262 cases (`100.000%` Tier 0; `1,050 / 1,328` 9-dir native JIT), **673 / 678** WPT CSS reftests (`672` exact), pinned React 19 / Vue 3 / Svelte 5 framework tests (`3 / 3`), and Wave 5 100-site compatibility at **43 / 100** recognizably correct desktop (**+21** vs clean baseline; `45.5` fidelity), **66 / 100** meaningful desktop (**68 / 100** Wave 4), **10 / 20** priority recognizable, **5 / 5** local interaction probes, and **0** crashes.
- **Performance & Memory**: `perf_lab --enforce` measures **26.06 ms** cold start, **0.14 ms** spare renderer assignment, and `0` frame drops across `60 / 120 / 240 Hz`; live Wave 5 RSS runs at `70.6–379.9 MB` (`10.0%–52.1%` of Chrome's process tree, `withaux.com` `12.47 s` warm).
- **Native macOS Preview**: Headless CLI tools run on macOS and Linux; on Apple Silicon (`macOS arm64`), `ae-shell` builds a native 2x Retina browser window (`Aux Engine Preview.app` `34M`, native `device_scale` page rendering) with multi-tab browsing, `NSMenu` bar, Find-in-Page, Zoom, New Tab Page, per-tab `SharedSubresourceCache`, standalone `15M` `.dmg` (`packaging/macos/`), and `out/aux-engine-preview-demo.mp4` walkthrough.

## Run locally

Install [rustup](https://rustup.rs/) and run the examples from the repository
root. Rustup selects the [pinned toolchain](rust-toolchain.toml) (1.99.0).
If fish finds rustup but cannot find Cargo or rustc, add the pinned
toolchain to the current shell with `set -gx PATH (dirname (rustup which cargo)) $PATH`.

```fish
cargo run -p ae-shell-headless -- '6 * 7'
cargo run -p ae-shell-headless -- render --builtin-fonts crates/ae-shell-headless/tests/pages/block.html target/block.png
cmp target/block.png crates/ae-shell-headless/tests/golden/block.png
```

The render command uses system fonts by default. Add `--builtin-fonts`
for reproducible pixel comparisons across hosts.

The expression prints `42`. A successful `cmp` prints nothing. The
[fixture guide](crates/ae-shell-headless/tests/pages/README.md) explains
what each page tests. The same render command accepts an HTTP(S) URL in
place of the input path.

## Open a native window & build the macOS DMG

On macOS arm64, launch local HTML files or `http(s)` URLs in the native tabbed browser (`--theme light|dark`, `--width`, `--height`), or build the standalone `.app` and `.dmg`:

```fish
cargo run -p ae-shell -- window crates/ae-shell-headless/tests/pages/block.html crates/ae-shell-headless/tests/pages/flex-grid.html
./packaging/macos/build-dmg.sh
./packaging/macos/verify-standalone.sh
```

See [macOS packaging guide](packaging/macos/README.md) for bundle verification details (`Aux Engine Preview.app`, `out/Aux-Engine-Preview.dmg`).

## Replay a browser session

Run the eight-step journey with an IPC worker and inspect the JSON trace.

```fish
cargo run -p ae-shell -- replay --surface headless --ipc-worker --json
```

Check for `steps_completed` equal to 8, process and state isolation, a
successful back/forward cache round trip and clean crash recovery. The
`macos` and `wayland` options exercise the corresponding surface adapters.
The Wayland replay adapter does not provide a native Linux window.

## Verify changes

Install Python 3.10 or newer, Node.js 26, [pnpm 11.28.12](package.json)
and `cargo-deny` (with `cargo install cargo-deny --locked`).
Provision the [pinned corpora](corpus-pins.toml) for workspace tests.
The workspace tests read WPT and html5lib files. Run the provisioning
command once per checkout and again when the pins change.

```fish
pnpm install --frozen-lockfile
node tools/ci/provision-corpora.ts --workspace-tests --corpora-root .corpora --out .corpora/report.json
cargo xtask verify
```

The [verification runner](xtask/src/main.rs) checks formatting, builds all
targets, runs Clippy and workspace tests, checks spec generation, runs a
fixture-based differential smoke test, type-checks the fuzz targets, and
audits dependencies and unsafe code. It also runs Oxlint and checks WPT
exclusions. Local runs skip the dependency audit if `cargo-deny` is missing
and skip both JavaScript tooling checks if Oxlint is missing.

[Cargo](.cargo/config.toml) sets `AUX_CORPORA_DIR` to the ignored
`.corpora/` directory inside this checkout. For a custom location, set
`AUX_CORPORA_DIR` to the absolute path used for `--corpora-root` before
running Cargo. Omit `--workspace-tests` to provision all five corpora and
the reference tools. Add `--verify-only` to check existing checkouts and
reference tools without fetching anything. The downloaded reference browser
is checked against its pinned ZIP digest and the files inside the archive.
Workspace verification exercises selected suites and
fixtures. See the [evidence guide](docs/EVIDENCE-BUNDLE.md) for reporting
full conformance runs.

## Find your way around

| Area | Start here |
| --- | --- |
| Research Preview & Compat | [Preview release notes](docs/RELEASE-NOTES-PREVIEW.md), [Preview status](docs/RESEARCH-PREVIEW-STATUS.md), [Compatibility matrix](docs/COMPATIBILITY-MATRIX.md), [Status baseline](docs/STATUS.md) |
| Architecture and milestones | [Specification](SPEC.md), [execution graph](docs/ROADMAP-EXECUTION-GRAPH.md), [working rules](AGENTS.md), [Evidence bundle](docs/EVIDENCE-BUNDLE.md) |
| Engine crates | [Workspace members](Cargo.toml), [crate sources](crates/), [render contract](docs/lane-contracts/render.md) |
| Shells, packaging & compat lab | [Headless CLI](crates/ae-shell-headless/src/main.rs), [reference shell](crates/ae-shell/src/main.rs), [macOS packaging](packaging/macos/README.md), [Compat Lab](tools/compat/README.md), [Rust SDK](crates/ae-embed/), [bindings](bindings/) |
| Safety, proofs & testing | [Unsafe ledger](security/unsafe-ledger.toml), [Unsafe floor](docs/security/UNSAFE-FLOOR.md), [Red-team pack](docs/security/REDTEAM-PACK.md), [proofs](proofs/README.md), [fuzzing](fuzz/README.md), [performance lab](docs/perf-lab.md) |

## Clean-Room & AI-Assisted Engineering

Aux Engine's core crates are clean-room Rust implementations with third-party dependency checks (`cargo-deny`) and pinned conformance oracles (`corpus-pins.toml`). This Public Research Preview was built with AI-assisted coding and verification agents operating under strict automated gates (`cargo xtask verify`, Miri strict provenance, `#![forbid(unsafe_code)]`, `security/unsafe-ledger.toml`, and Chrome differential testing). See [RELEASE-NOTES-PREVIEW.md](docs/RELEASE-NOTES-PREVIEW.md#clean-room--ai-assisted-engineering-disclosure) for details.

## Contributing

See [Contributing](CONTRIBUTING.md) for bug reports, tests and pull requests.
Report security concerns [privately](SECURITY.md).

## License

Aux Engine is licensed under the [MIT License](LICENSE).
Bundled data and fixtures retain their [third-party notices](THIRD_PARTY.md).
