# Aux Engine

**Aux Engine** (`ae-*`) is a standalone, clean-room web engine written from scratch in Rust — built for standards exactness, bare-metal speed, formal memory safety, un-nerfed platform capabilities, and first-class agent-native primitives.

- **Master Specification**: [SPEC.md](SPEC.md)
- **Current status of local `main`**: [docs/STATUS.md](docs/STATUS.md)
- **End-to-End Execution Plan & Dependency Graph**: [docs/ROADMAP-EXECUTION-GRAPH.md](docs/ROADMAP-EXECUTION-GRAPH.md)
- **Agent Working Rules**: [AGENTS.md](AGENTS.md)
- **Unsafe Code Ledger**: [security/unsafe-ledger.toml](security/unsafe-ledger.toml)

## Target Platforms

1. **macOS** (Apple Silicon `arm64`, primary)
2. **Linux** (`x86_64` & `aarch64`, secondary)

Cross-platform traits preserve clean extensibility for Windows, iOS (`BrowserEngineKit`), and Android.

## Workspace Layout (M0 Foundations)

| Crate | Tier | Purpose |
| --- | --- | --- |
| `crates/ae-base` | Tier 0 (`forbid(unsafe_code)`) | Generational `NodeSlot` allocator, `AtomTable` string interner, `SiteKey`/`StoragePartitionId`/`ProcessId` core identities |
| `crates/ae-ipc-schema` | Tier 0 (`forbid(unsafe_code)`) | Versioned, length-bounded, zero-panic binary IPC wire schema and round-trip codec |
| `crates/ae-ipc` | Tier 1 (audited) | Framed Unix-socket IPC channels with strict payload limits and fail-closed validation |
| `crates/ae-sandbox` | Tier 1 (audited) | Per-OS kernel sandbox enforcement (macOS Seatbelt, Linux `PR_SET_NO_NEW_PRIVS`/Landlock) and child launcher |
| `crates/ae-kernel` | Tier 0 (`forbid(unsafe_code)`) | Process broker, capability minting, and pre-warmed spare renderer pool |
| `crates/ae-renderer` | Tier 0 (`forbid(unsafe_code)`) | Sandboxed child renderer entry point enforcing OS sandbox before any IPC decode |
| `crates/ae-testing` | Tier 0 (`forbid(unsafe_code)`) | `wpt.fyi`-compatible conformance ratchet checker and end-to-end sandbox integration tests |
| `xtask` | Tier 0 (`forbid(unsafe_code)`) | Workspace verification runner (`fmt`, `clippy`, `test`, `cargo-deny`, unsafe-ledger & anti-slop ratchet, `oxlint`) |

## Quickstart

```sh
# Run the full local verification suite (fmt, clippy, tests, cargo-deny, unsafe-ledger, anti-slop, oxlint)
cargo xtask verify

# Inspect the live unsafe-code audit ledger
cargo xtask ledger

# Run JS/TS anti-slop lint (for tools/, future devtools-ui/, and bindings/ts/)
pnpm lint
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
