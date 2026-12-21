# Moonshot 04 baseline (2026-12-20)

Recorded by the integrator before Moonshot 04 edits. Historical Moonshot 03
numbers are not current; this file keys later measurements to the exact tree.

## Revision and host

- Baseline `main`: `c9ea729c5095e3a9e58a805a8b34b57212eaaa94`
  ("Resumed wave: WPT DOM, Test262, CSS, a11y, wasm, net, media, storage, Rune host")
- Commit timestamp: 2026-12-20T18:34:07-06:00
- Working tree at record start: clean (before adding `docs/MOONSHOT-04-*.md`).
- Host: Darwin 27.3.0 arm64, Apple M1 Pro, 10 logical CPUs, 32 GiB RAM.
- Toolchain: `rustc 1.99.0 (b940084d7 2026-09-28)`, `cargo 1.99.0 (5f94df478 2026-08-27)`.
- Corpus pins (`corpus-pins.toml` sha256
  `fe34a8883b8f720e9c1caadee3c4a7632ba7d83f178136d398dbe61df31fe363`):
  - WPT `791182be1d23ddd7e5d05b14d07fd53fe6c76c7f`
  - Test262 `380d42b73e4b386bdd4364655ca130b03c3ba735`
  - html5lib-tests `c5495c539ca8a79c3c5107f5f14010bcff9a35d5`
  - webref `a25be9ee875449b4849f47c82c7da36a72f82e5a`
  - wasm-spec `bd8d0ce97aec7c9e85cef104c387327a2c4e675b`
  - oracles: Node 26.13.1 V8, system JSC, Chrome for Testing 160.0.8195.7.

## Baseline verification

Command: `cargo xtask verify > /tmp/aux-verify-baseline.log 2>&1`

Result: **FAILED (exit 101) at the workspace Clippy gate** on the resumed tree.
The log (`sha256 5114eeb17a97339e25c00d7de3d594913edc0aac7e32b064b65c40e4eac7b536`)
shows:

- `cargo fmt --all -- --check`: pass.
- `cargo build --workspace --all-targets`: completed in 49m19s under host load.
- `cargo clippy --workspace --all-targets -- -D warnings`: failed on a
  pre-existing `clippy::too_many_arguments` (8/7) in
  `crates/ae-runtime/src/dom/hit_test.rs:1075` (`fn visit`). Tests, specgen,
  corpus smokes, parse audits, oracle smoke, fuzz compile, `cargo-deny`, ledger,
  Oxlint and binding parity were not reached in this run.

The first integration commit fixes that lint by grouping the immutable
hit-walk inputs into a `HitWalk` struct; the full verification gate is rerun on
the integrated candidate before it is reported green.

Linux x86-64 and Linux arm64 verification is defined in
`.github/workflows/ci.yml` but was not run on this macOS host and is
unmeasured for the baseline itself. Moonshot 04 uses a Boat large Linux x86-64
VM (`bx_uuv9a5qv`, Ubuntu 24.04, 8 vCPU, 15 GiB) to run the Linux gate on the
integrated candidate.

## Committed conformance baselines at this revision

| Suite | Receipt | Result |
| --- | --- | --- |
| CSS Color reftests | `evidence/reftests/css-color.json` | 320 pass / 1 upstream `rel=mismatch` skip of 321; 319 pixel-identical |
| CSS Display reftests | `evidence/reftests/css-display.json` | 226/226 pass, 226 pixel-identical |
| CSS Nesting reftests | `evidence/reftests/css-nesting.json` | 17/17 pass, 17 pixel-identical |
| CSS Shadow reftests | `evidence/reftests/css-shadow.json` | 114/114 pass, 114 pixel-identical |
| Test262 Tier 0 full corpus | `evidence/test262-full-2026-12-19.json` | 52,336/52,336 passed, 0 harness errors |
| Test262 Tier 2 full corpus | `evidence/test262-full-2026-12-19-tier2.json` | 42,481/52,218 emitted/executed count (42,481 passed, 1,957 failed, 5,514 unavailable, 309 deoptimized, 0 harness errors); STATUS flags stale pre-fix rows, fresh rerun required |
| WPT DOM IDL harness (14 selected files) | `evidence/wpt-idlharness-dom.json` | 1,496 pass / 620 fail / 39 unsupported of 2,155 |
| WPT `html/dom/idlharness` | `evidence/wpt-idlharness-html-dom.json` | 1,102 pass / 1,785 fail / 1 unsupported of 2,888 |
| Static WPT accessibility corpus | `evidence/moonshot03/a11y-wpt-2026-12-19.md` | 1,088/1,088 runnable assertions; 110 style/shadow-dependent skips, 14 unsupported/ambiguous |
| Wasm current-spec core | `evidence/moonshot03/wasm-sweep-2026-12-19.md` | 65,492/65,492 directives (259 files); threads 459/459 (13 files) |

Latest WPT DOM directory receipts (`evidence/wpt-dom-*.json`) and the
`html/dom` reflection receipts are present in `evidence/`; `docs/STATUS.md`
records their latest totals. They are slices, not the whole WPT corpus.

## Unreconciled work at baseline

No other workers were mid-flight in local `main`; the working tree was clean.
The prior Moonshot 03 open list was: mac GUI replay blocked by the headless
session (`NSWindow windowNumber == 0`), Linux arm64/Wayland, full workspace
`cargo xtask verify` pending on the resumed tree, `shape-outside`, remaining
DOM failure classes, WPT media/storage adapters, and the Moonshot 04 gates
listed in [docs/MOONSHOT-04-STATUS.md](../../docs/MOONSHOT-04-STATUS.md).
