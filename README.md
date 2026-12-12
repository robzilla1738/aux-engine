# Aux Engine

[Aux Engine](https://github.com/robzilla1738/aux-engine) is a standalone,
clean-room Rust web engine. This repository builds independently of the Aux
browser. Work from the root of `main`. The `transfer-snapshot` branch is a
machine-transfer archive and is unnecessary for development.

The headless shell evaluates JavaScript and renders local HTML or HTTP(S)
pages to PNG. The reference shell supports tabs, navigation, and multi-surface
interactive replay (`macos`, `wayland`, `headless`) over [`ae-embed`](crates/ae-embed/)
and [`ae-agent`](crates/ae-agent/) primitives.
See [current status](docs/STATUS.md) for feature coverage,
test results, and open work. The [roadmap queue](docs/ROADMAP-EXECUTION-GRAPH.md#current-work-queue)
lists the next implementation tasks and the evidence needed for each.
The primary target is macOS on Apple Silicon,
followed by Linux on x86-64 and arm64.

## Run locally

Use rustup with the [pinned Rust toolchain](rust-toolchain.toml) (1.99.0),
Python 3.10 or newer, Node.js 26, and [pnpm 11.28.12](package.json). Install
`cargo-deny` for the dependency audit. Run these commands from the repo root.
If fish finds rustup but cannot find Cargo or rustc, add the pinned
toolchain to the current shell with `set -gx PATH (dirname (rustup which cargo)) $PATH`.

```fish
pnpm install --frozen-lockfile
cargo run -p ae-shell-headless -- '6 * 7'
cargo run -p ae-shell-headless -- render crates/ae-shell-headless/tests/pages/block.html target/block.png
cmp target/block.png crates/ae-shell-headless/tests/golden/block.png
```

The expression prints `42`. A successful `cmp` prints nothing. The
[fixture guide](crates/ae-shell-headless/tests/pages/README.md) explains
what each page tests. The same render command accepts an HTTP(S) URL in
place of the input path.

## Replay a browser session

Run the eight-step journey with an IPC worker and inspect the JSON trace.

```fish
cargo run -p ae-shell -- replay --surface headless --ipc-worker --json
```

Check for `steps_completed` equal to 8, process and state isolation, a
successful back/forward cache round trip and clean crash recovery. The
`macos` and `wayland` options exercise the corresponding surface adapters.
Native window event loops and Linux host verification remain open.

## Verify changes

First provision the [pinned corpora](corpus-pins.toml) for workspace tests.
The workspace tests read WPT and html5lib files. Run the provisioning
command once per checkout and again when the pins change.

```fish
node tools/ci/provision-corpora.ts --workspace-tests --corpora-root .corpora --out .corpora/report.json
cargo xtask verify
```

The [verification runner](xtask/src/main.rs) checks formatting, builds all
targets, runs Clippy and workspace tests, checks spec generation, runs a
fixture-based differential smoke test, type-checks the fuzz targets, and
audits dependencies and unsafe code. It also runs Oxlint and checks WPT exclusions. Outside CI,
a missing `cargo-deny` or missing local Oxlint installation skips the
corresponding checks.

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

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
