# Aux Engine — Agent Working Rules

Read [SPEC.md](SPEC.md) (binding architectural contract), [docs/STATUS.md](docs/STATUS.md) (what local `main` actually does today), [docs/roadmap/README.md](docs/roadmap/README.md) (live packet state and execution order in `docs/roadmap/packets.json`), and [docs/ROADMAP-EXECUTION-GRAPH.md](docs/ROADMAP-EXECUTION-GRAPH.md) (older N00–N21 requirement index) before writing code. Historical measurements in the roadmap are not the current status.

## Core Invariants

1. **Standalone & Clean-Room**: Aux Engine (`ae-*`) is a standalone, embedder-agnostic Rust web engine. Never couple core crates to an external browser shell. Never introduce forked upstream codebases where `SPEC.md` specifies clean-room ownership (`ae-raster`, `ae-gpu`, `ae-shader`, `ae-h2`/`ae-h3`, `ae-a11y`, `devtools-ui/`).
2. **Tiered Memory Safety**: Every crate starts at Tier 0 (`#![forbid(unsafe_code)]`, strict pointer-cast Clippy denials, nightly `-D implicit_provenance_casts` + Miri strict provenance). `unsafe` is allowed **only** in Tier 1 and Tier 2 crates declared in `security/unsafe-ledger.toml`, with a `// SAFETY:` proof immediately above every block. The ledger budget may only decrease without an approved exception.
3. **Zero Slop & Zero Stubs**:
   - No `todo!()`, `unimplemented!()`, `dbg!()`, dead code, or silent fallback stubs on web-exposed paths.
   - No `.unwrap()` / `.expect()` / `panic!()` on untrusted network, IPC, parser, script, or media input.
   - No hardcoded test filenames, WPT URLs, benchmark names, or site hacks.
   - Only add a crate to workspace `Cargo.toml` when its owning outcome node implements real, tested functionality.
   - Every web feature needs a live non-test caller; a library-only checkpoint is not done.
4. **Spec Traceability**: Cite exact spec sections in doc comments on standards algorithms (`/// Spec: WHATWG HTML §13.2.5.1`).
5. **Maximum Capability, Zero Nerfs**: Guard against untrusted web content at process, capability, and parser boundaries — never restrict the user or embedder.
6. **Verify Before Hand-Off**: Run `cargo xtask verify` (formatting, Clippy `-D warnings`, workspace tests, `cargo-deny`, unsafe-ledger ratchet, anti-slop audit, and Oxlint for JS/TS tooling) plus `python3 -B tools/ci/check_packets.py` and `python3 -B tools/ci/check_roadmap.py` before considering any change complete.
