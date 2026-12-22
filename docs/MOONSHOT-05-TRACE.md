# Moonshot 05 Lane S — phase tracing and 300-page replay corpus

> **Superseded for order and status.** This file is history; see [roadmap/README.md](roadmap/README.md) for current program state.

Baseline `main` SHA: `78981346836b756743e69e26166f53d8d229457d`.
Branch: `m05/trace`.

## Always-on per-page phase tracing

`crates/ae-base/src/phase_trace.rs` defines the shared trace session, the 14
required phases (`dns`, `connect`, `tls`, `fetch`, `parse`, `script_compile`,
`script_run`, `style`, `layout`, `paint`, `raster`, `ipc`, `idle_wait`, `fetch_wait`), RAII
spans, named marks, LCP candidate area, and the stable
`aux-engine/phase-trace@1` JSON receipt.

Instrumentation points on the real render path:

- `ae-net::client`: DNS (`to_socket_addrs`), TCP connect, TLS handshake/ALPN,
  and whole fetch span.
- `ae-js-vm::exec::Realm`: script parse/compile/link (`ScriptCompile`) and
  execution/timers/modules (`ScriptRun`).
- `ae-runtime::WindowProxy::set_document_html`: HTML parse span.
- `ae-shell-headless::render`: XHTML import parse, style collection/cascade,
  layout build/paint, display-list/text lowering, CPU rasterize, PNG encode,
  post-load animation-frame idle wait, `load` and `first_paint` marks, and
  LCP candidate area from painted glyph/image display items clipped to the
  viewport. `render_html`, `render_xhtml`, and `render_url` always collect a
  `PhaseTrace` into `RenderedPage::phase_trace`.
- `ae-shell-headless::net_loader`: subresource prefetch worker threads inherit
  the page trace session so their network phases are recorded on the same
  receipt. `fetch_wait` covers the page thread while it blocks on them.
- `ae-renderer`: IPC recv/send spans and a per-load renderer trace session
  (writes `renderer-<pid>-<view>-<nav>-<request>.json` to
  `AE_PHASE_TRACE_DIR` when set). Failed/cancelled loads clear the session.

When no trace session is active, `phase_trace::span` is just a thread-local
emptiness check and an inert guard.

CLI receipts:

```sh
ae-shell-headless render page.html out.png --trace trace.json --report report.json
```

`--report` also carries `phase_trace`, and `--trace` writes the standalone
per-page JSON receipt. `RenderedPage::phase_trace.to_json()` is the same
receipt for embedders.

Trace schema includes `phases` for all 14 phases with `count`/`total_ns`/
`self_ns`/`max_ns`, `spans` (`phase`/`start_ns`/`duration_ns`/`self_ns`),
`marks` (`load`, `first_paint`, `script_cutoff`), and `timings` (`first_paint_ns`, `lcp_ns`, `load_ns`,
`lcp_area_px2`, nullable when unmeasured).

`total_ns` counts a nested span in every phase that encloses it. `self_ns`
subtracts spans nested on the same thread and page, so the `idle_wait` self time
is what the post-load drain spent outside script, style, layout and fetch spans.

A script the evaluation deadline stops after `load` leaves the page in whatever
state it had reached. The render report names that instead of passing the page off
as finished: `script_cutoffs`, `script_cutoff_messages` and
`post_load_budget_reached` in `--report`, an `INCOMPLETE` note on the CLI line,
and one `script_cutoff` mark per stop. The deadline itself is unchanged.

`tools/perf/page_load_lab.py` serves delayed local pages to one or two binaries
and prints these fields side by side.

Guarding tests:

- `cargo test -p ae-base` (schema has all 14 phases, span/mark/timing
  recording, inert when off, worker session sharing, nested restore).
- `cargo test -p ae-shell-headless --test phase_trace` (offline render,
  real local HTTP render with DNS/connect/fetch, CLI JSON receipt).
- `cargo test -p ae-net tls_loopback_tests::phase_trace_records_dns_connect_tls_and_fetch`
  (real TLS loopback records DNS/connect/TLS/fetch).
- `cargo test -p ae-testing --test replay_render`.

## Deterministic 300-page replay corpus and runner

Corpus: `tools/perf/replay-corpus/300-pages.tsv` (generated deterministically
by `tools/perf/gen_replay_corpus.py`), 300 explicit `PAGE` entries and 309
recorded `RESPONSE` entries (HTML, 5 CSS, 3 JS, 1 PNG). Responses are stored as
status, Content-Type, and base64 body; replay needs no live network.

Local replay server: `crates/ae-testing/src/replay.rs` (`ReplayServer` bound to
`127.0.0.1:0`, persistent HTTP/1.1, exact recorded bytes, deterministic 404 for
unknown paths, loopback only).

Runner:

- `crates/ae-testing/src/bin/replay_bench.rs`: `--serve` mode starts the local
  replay server; measure mode loads every corpus page through the release
  `render_url` path and writes `aux-engine/replay-aux/1` JSON with per-page
  phase timings and optional `--trace-dir` per-page receipts.
- `tools/perf/replay-chrome.ts`: minimal CDP driver for Chrome (Performance
  paint/LCP/navigation entries; LCP via PerformanceObserver).
- `tools/perf/replay-bench.ts`: orchestrator with `/usr/bin/time` process
  rusage for Aux CPU/peak RSS, `ps` process-tree sampling (20 ms) for Chrome
  CPU/peak RSS, and `aux-engine/replay-comparison/1` report. If Chrome is
  unavailable or fails to start, the report records `measured: false` with the
  reason, `comparison: null`, and exits nonzero (never fabricates numbers).
- `tools/perf/replay-bench.sh`: builds release `replay_bench` and runs the
  comparison.

Reproducible command:

```sh
tools/perf/replay-bench.sh \
  --out evidence/moonshot05/replay-corpus-300-baseline.json \
  --trace-dir target/replay/traces
```

## Baseline receipt (measured on this host)

Host: macOS arm64 (`darwin 27.3.0`, Apple M1 Pro, 10 CPUs), viewport
1280x800, corpus sha256
`9d1ea2f3abf9e3e93e16d983bf6e29c5437f8f854cfe66735c6bee3257463c47`.
Report: `evidence/moonshot05/replay-corpus-300-baseline.json` (300/300 pages
succeeded; 300 per-page trace receipts emitted by `--trace-dir`).

| Aux Engine metric (300 pages) | Value |
| --- | --- |
| First paint median / mean / p95 | 16.863 / 17.045 / 20.327 ms |
| LCP median / mean / p95 | 16.863 / 17.045 / 20.327 ms |
| Load median / mean / p95 | 5.103 / 5.287 / 6.847 ms |
| Wall median / mean / p95 | 31.279 / 31.371 / 37.046 ms |
| Total CPU (`/usr/bin/time -l` rusage) | 9010 ms |
| Peak RSS (`/usr/bin/time -l`) | 153.563 MiB |

Chrome comparison: **unmeasured on this host**. Both pinned Chrome for Testing
160.0.8195.7 and system Google Chrome 159.0.8154.108 abort before exposing
DevTools on this machine with macOS launchd/XPC error 141
(`bootstrap_check_in ...MachPortRendezvousServer ... unknown error code
(141)` / crashpad bootstrap error 14), the same host XPC blocker documented for
the local macOS verify gate. The harness correctly recorded `chrome.measured:
false`, `comparison: null`, and exited 2. No Chrome numbers are claimed.

Sample receipt: `evidence/moonshot05/phase-trace-sample.json`.

## Focused verification run

- `cargo fmt` on all modified crates.
- `cargo clippy -p ae-base -p ae-net -p ae-js-vm -p ae-runtime -p ae-shell-headless -p ae-renderer -p ae-testing --tests -- -D warnings`: clean.
- Oxlint on `tools/perf/replay-bench.ts` and `tools/perf/replay-chrome.ts`: clean.
- `cargo test -p ae-base`: 9 passed.
- `cargo test -p ae-net --lib`: 231 passed.
- `cargo test -p ae-runtime --lib`: 137 passed.
- `cargo test -p ae-js-vm --lib`: 504 passed.
- `cargo test -p ae-testing --lib replay::`: 3 passed.
- `cargo test -p ae-testing --test replay_render`: 1 passed.
- `cargo test -p ae-shell-headless --test phase_trace`: 3 passed.
- `cargo test -p ae-shell-headless` (full crate): 58 lib passed, 4 lib failed
  in pre-existing font-corpus tests that read
  `env!("AUX_CORPORA_DIR")/wpt/...` (`No such file or directory` — the
  worktree has no `.corpora` checkout); integration `phase_trace` passed.
- Full `cargo xtask verify` not run in this lane; Linux/macOS gates remain for
  the integrator. Chrome comparison remains unrun on a host with working
  launchd/XPC.
