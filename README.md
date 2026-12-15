# Aux Engine

Aux Engine is an experimental web engine written in Rust. It builds
independently of the Aux browser. Evaluate JavaScript, render HTML to a
PNG, or embed a web view with the [Rust SDK](crates/ae-embed/).

The headless tools run on macOS and Linux. On Apple Silicon Macs, the
reference shell also opens a native window with tabs, an address bar,
navigation and scrolling. See [current capabilities and known gaps](docs/STATUS.md)
and the [roadmap](docs/ROADMAP-EXECUTION-GRAPH.md#current-work-queue).

**Use controlled test pages.** The engine is under development and its
security boundaries are incomplete. See the [security policy](SECURITY.md).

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

## Open a native window

On macOS arm64, pass one local file per tab. Close the window to exit.

```fish
cargo run -p ae-shell -- window crates/ae-shell-headless/tests/pages/block.html crates/ae-shell-headless/tests/pages/flex-grid.html
```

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
| Architecture and milestones | [Specification](SPEC.md), [execution graph](docs/ROADMAP-EXECUTION-GRAPH.md), [working rules](AGENTS.md) |
| Engine crates | [Workspace members](Cargo.toml), [crate sources](crates/), [render contract](docs/lane-contracts/render.md) |
| Shells and embedding | [Headless CLI](crates/ae-shell-headless/src/main.rs), [reference shell](crates/ae-shell/src/main.rs), [Rust SDK](crates/ae-embed/), [language bindings](bindings/) |
| Safety and testing | [Unsafe ledger](security/unsafe-ledger.toml), [proofs](proofs/README.md), [fuzzing](fuzz/README.md), [performance lab](docs/perf-lab.md) |

## Contributing

See [Contributing](CONTRIBUTING.md) for bug reports, tests and pull requests.
Report security concerns [privately](SECURITY.md).

## License

Aux Engine is licensed under the [MIT License](LICENSE).
Bundled data and fixtures retain their [third-party notices](THIRD_PARTY.md).
