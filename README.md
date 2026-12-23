# Aux Engine (Public Research Preview)

Aux Engine (`ae-*`) is an experimental, standalone, clean-room web engine written in Rust — built without embedding Chromium/Blink, Gecko, or WebKit. Evaluate JavaScript, render web pages headlessly, run Chromium differential compatibility suites, launch the native Apple Silicon browser (`Aux Engine Preview.app`), or embed a web view with the [Rust SDK](crates/ae-embed/).

> **Experimental Research Preview**: Aux Engine is under active development and is **NOT suitable for sensitive or authenticated browsing** (banking, credentials, personal accounts, or untrusted hostile sites). See [SECURITY.md](SECURITY.md), [RELEASE-NOTES-PREVIEW.md](docs/RELEASE-NOTES-PREVIEW.md), and [COMPATIBILITY-MATRIX.md](docs/COMPATIBILITY-MATRIX.md).

## Current state

[STATUS.md](docs/STATUS.md) is the current scoreboard. It is generated from receipts under [`evidence/`](evidence/), names the commit each result was measured at when the receipt records one, and counts every test that did not run as a failure or an open gap. As of December 23, 2026:

- **Memory safety**: 46 of the 56 `ae-*` crates and `xtask` enforce `#![forbid(unsafe_code)]`. The others hold counted `unsafe` lines inside their ledger budgets, with 0 violations ([ledger](security/unsafe-ledger.toml), [floor](docs/security/UNSAFE-FLOOR.md)).
- **Verification**: `cargo xtask verify` passes all 21 steps on macOS arm64 (macOS 27) and on virtualized Linux x86-64 and arm64 hosts. CI runs it on macOS 15 arm64, Linux x86-64 and Linux arm64, and runs Miri strict provenance on the portable crates. The macOS 15 job fails: sandboxed processes do not start on that version yet. The fix is [not landed](docs/roadmap/README.md#unlanded-work-december-23-2026).
- **JavaScript**: in an uncommitted run on December 23 the interpreter passed 52,317 of the 52,336 runnable Test262 cases. The committed receipt, over all four execution tiers together, stands at 119,140 of 209,344.
- **Web platform tests**: 19,234 of 134,275 items pass in the full-suite receipt. The pinned Chrome passes 63,415 in the same setup, where 56,605 did not run.
- **Real sites**: in the 100-site lab, 72 desktop renders are meaningful, 63 are recognizable, 10 time out and none crash.
- **Speed**: a warm start reaches its first frame in 42 ms and a cold start in 303 ms on a quiet virtualized Linux host, against a 150 ms target. Earlier receipts put cold live renders of three real pages at 4.7 to 10.2 times Chrome's time.

[Changes since the receipts](docs/STATUS.md#changes-since-these-receipts) lists what has landed since they were recorded, and the known gaps. The most visible one: in the browser window, images and fonts from the network do not appear on a page's first load unless they are cached. Work on that and other areas exists on branches that have not landed; see [program state](docs/roadmap/README.md#unlanded-work-december-23-2026).

**Known crash**: a page with extremely deep markup nesting can exhaust the native stack and end the process that renders it. Runaway script recursion does not. It throws a `RangeError` that the page can catch.

On Apple Silicon, `ae-shell` also builds a native browser window, `Aux Engine Preview.app`, with tabs, Find-in-Page, zoom and Retina rendering. Linux has the headless tools and no native window. The [preview release notes](docs/RELEASE-NOTES-PREVIEW.md) and [compatibility matrix](docs/COMPATIBILITY-MATRIX.md) are dated records of the December 15 preview.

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
audits dependencies and unsafe code. It also checks the language bindings,
runs Oxlint and checks WPT exclusions. Local runs skip the dependency audit if `cargo-deny` is missing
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
| Current status | [Generated scoreboard](docs/STATUS.md), [program state and packet order](docs/roadmap/README.md), [scoreboard tool](tools/scoreboard/README.md) |
| December 2026 preview (dated) | [Preview release notes](docs/RELEASE-NOTES-PREVIEW.md), [Preview status](docs/RESEARCH-PREVIEW-STATUS.md), [Compatibility matrix](docs/COMPATIBILITY-MATRIX.md) |
| Architecture and milestones | [Specification](SPEC.md), [execution graph requirement index](docs/ROADMAP-EXECUTION-GRAPH.md), [working rules](AGENTS.md), [Evidence bundle](docs/EVIDENCE-BUNDLE.md) |
| Engine crates | [Workspace members](Cargo.toml), [crate sources](crates/), [render contract](docs/lane-contracts/render.md) |
| Shells, packaging & compat lab | [Headless CLI](crates/ae-shell-headless/src/main.rs), [reference shell](crates/ae-shell/src/main.rs), [macOS packaging](packaging/macos/README.md), [Compat Lab](tools/compat/README.md), [Rust SDK](crates/ae-embed/), [bindings](bindings/) |
| Speed | [Phase trace](docs/MOONSHOT-05-TRACE.md), [page load lab](tools/perf/page_load_lab.py), [performance lab](docs/perf-lab.md), [tuning runbook](docs/perf-tuning.md) |
| Safety, proofs & testing | [Unsafe ledger](security/unsafe-ledger.toml), [Unsafe floor](docs/security/UNSAFE-FLOOR.md), [Red-team pack](docs/security/REDTEAM-PACK.md), [proofs](proofs/README.md), [fuzzing](fuzz/README.md), [conformance harnesses](tools/conformance/README.md) |

## Clean-Room & AI-Assisted Engineering

Aux Engine's core crates are clean-room Rust implementations with third-party dependency checks (`cargo-deny`) and pinned conformance oracles (`corpus-pins.toml`). This Public Research Preview was built with AI-assisted coding and verification agents operating under strict automated gates (`cargo xtask verify`, Miri strict provenance, `#![forbid(unsafe_code)]`, `security/unsafe-ledger.toml`, and Chrome differential testing). See [RELEASE-NOTES-PREVIEW.md](docs/RELEASE-NOTES-PREVIEW.md#clean-room--ai-assisted-engineering-disclosure) for details.

## Contributing

See [Contributing](CONTRIBUTING.md) for bug reports, tests and pull requests.
Report security concerns [privately](SECURITY.md).

## License

Aux Engine is licensed under the [MIT License](LICENSE).
Bundled data and fixtures retain their [third-party notices](THIRD_PARTY.md).
