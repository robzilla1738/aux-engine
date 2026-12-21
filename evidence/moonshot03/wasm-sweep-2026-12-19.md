# WebAssembly fresh sweep and proposal audit — 2026-12-19

Lane: moonshot03 WebAssembly lane (`crates/ae-wasm/**`).

## Environment

- Base commit: `37cdbae58` (`main`, clean).
- Fresh sweep binary: `target/debug/wast_runner` built 2026-12-18 19:14 from
  the existing `ae-wasm` / `ae-testing` sources. Other lanes held the shared
  Cargo build lock during this lane, so the shipped runner binary was used for
  the sweep. It executes the unchanged `exec`/`validate` paths touched by this
  lane (this lane only added host constructors, helper semantics and tests).
- Corpus: `.corpora/wasm-spec/test/core` (the current-spec core directories).
- Raw per-file output: `evidence/moonshot03/wasm-sweep-2026-12-19.log`.

## Current-spec core sweep

**259 / 259 `.wast` files ran; 65,492 / 65,492 directives matched; 0 failures;
0 unimplemented directives.** Every file exited cleanly.

| Directory | Files | Matched / total | Mismatches |
| --- | ---: | ---: | ---: |
| `test/core` (top level) | 97 | 21,334 / 21,334 | 0 |
| `test/core/bulk-memory` | 8 | 7,485 / 7,485 | 0 |
| `test/core/exceptions` | 5 | 128 / 128 | 0 |
| `test/core/gc` | 17 | 837 / 837 | 0 |
| `test/core/memory64` | 25 | 8,719 / 8,719 | 0 |
| `test/core/multi-memory` | 41 | 912 / 912 | 0 |
| `test/core/relaxed-simd` | 7 | 79 / 79 | 0 |
| `test/core/simd` | 59 | 25,998 / 25,998 | 0 |
| **Total** | **259** | **65,492 / 65,492** | **0** |

This supersedes the 2026-12-09 evidence files (which are no longer present on
`main`). The current spec suite already includes `gc`, `memory64`,
`relaxed-simd`, `multi-memory`, and `exceptions`; all of them are exact.

## Full vendored `test/**` tree

`find .corpora/wasm-spec/test -name '*.wast'` = 266 files. All 266 ran
(`evidence/moonshot03/wasm-full-vendored-2026-12-19.log`): **65,527 / 65,616
directives matched; 4 files / 89 directives mismatched; 0 unimplemented.**

- `test/custom/custom`, `test/custom/name`,
  `test/custom/metadata.code.branch_hint` — all 3 files / 28 directives exact.
- `test/legacy/exceptions/core/{try_catch,try_delegate,rethrow,throw}.wast` —
  7 / 96 directives. These four use the superseded pre-standard exception
  instruction set (`try`/`catch`/`delegate`/`rethrow`); the standard
  `try_table`/`throw` suite in `test/core/exceptions` is exact.

## Threads proposal suite (not vendored)

`.corpora/wasm-spec/test/core` has **no `threads` directory** — the threads
proposal tests are missing from the vendored corpus. The official
`WebAssembly/threads` suite was fetched to `/tmp/wasm-threads` at commit
`cc535ad` (`Add atomic ordering param to memop (#257)`, 2026-07-30) and its
`test/core/threads/*.wast` ran with the shipped runner:
**13 / 13 files, 459 / 459 directives matched, 0 failures, 0 unimplemented**
(`evidence/moonshot03/wasm-threads-sweep-2026-12-19.log`). That includes
`atomic.wast` (372 directives, including "unshared memory is OK" for all
atomic ops and wait traps on unshared memory), all six litmus tests
(`LB`/`MP`/`SB`, atomic and non-atomic), `simple`, `thread`, `nested`,
`deeply_nested`, `unlinkable`, and `wait_notify`.

The rest of the threads fork's `test/core` is an older spec snapshot; it was
not used for scoring because its diagnostics predate current core and
multi-memory. Its only shared-memory-specific mismatches are expected:
`memory.wast` asserts multiple memories are invalid (current core allows
them), and old diagnostic wording.

## Proposal audit (`crates/ae-wasm`)

All listed proposals are implemented in the current crate; audit confirmed:

- **memory64**: 64-bit memories/tables, limits, effective addresses, load/store,
  bulk fill/copy/init, data init, imports, grow sentinels, and tables execute;
  `core/memory64` 25/25 files, 8,719/8,719 exact.
- **threads/atomics**: shared memory types, validation/alignment, all 0xFE
  atomic ops (loads/stores/RMW/cmpxchg incl. sub-width), wait/notify, FIFO
  waiter queue, and cross-agent visibility execute; threads proposal 13/13
  files, 459/459 exact.
- **GC**: structs, arrays, i31, casts/tests, subtyping, ref.eq, extern
  conversions, and packed fields execute; `core/gc` 17/17, 837/837 exact.
- **relaxed SIMD**: all relaxed opcodes run deterministically; `core/relaxed-simd`
  7/7, 79/79 exact.
- **tail calls**: `return_call`, `return_call_indirect`, `return_call_ref`,
  `call_ref` and signature checks run; core/return_call* files exact.
- **exceptions**: `try_table`/`throw`/`throw_ref`/`ref.null exn` run;
  `core/exceptions` 5/5, 128/128 exact.
- **multi-memory**: indexed memories/memargs/bulk ops/imports run;
  `core/multi-memory` 41/41, 912/912 exact.

### Gaps fixed in this lane

1. **Threads helper semantics (`crates/ae-wasm/src/threads.rs`)** — the
   threads proposal allows atomic loads, stores, RMWs, cmpxchg, and notify on
   unshared memories; only `memory.atomic.wait32/64` traps on unshared memory.
   `AtomicInstruction::requires_shared_memory` / `check_memory` and
   `AtomicMemory` previously rejected all atomics on unshared memory.
   - `requires_shared_memory` is now true only for `Wait32`/`Wait64`;
     `check_memory` returns `Trap::UnsharedMemory` only for a wait on unshared
     memory.
   - `AtomicMemory` now permits unshared load/store/RMW/cmpxchg/notify, and
     implements wait result semantics (not-equal -> 1, finite matching timeout
     -> 2, unshared -> trap; matching infinite wait remains
     `Unsupported` in this single-agent, no-notifier view).
   - Tests updated/added in `threads.rs`, including interpreter execution of
     all atomic ops on unshared memory (mirrors upstream `atomic.wast`).
2. **Host shared memory constructors (`crates/ae-wasm/src/exec.rs`)** —
   added `Store::new_shared_memory` (32-bit) and
   `Store::new_shared_memory64`; validates page alignment, page count against
   declared maximum, and 32/64-bit page bounds, with `shared = true`.
   Tests in `memory64.rs` link them into shared modules, reject mismatched
   shared declarations, and cover invalid limits.
3. **Shared-memory64 + atomics tests (`crates/ae-wasm/src/memory64.rs`)** —
   verified i64.atomic load/store/RMW, unaligned traps, wait64 result
   semantics on shared memory64, unshared wait trap, and notify counts.
4. **Documentation corrections** in `exec.rs`/`threads.rs` (stale claims that
   one agent could never observe another agent's wait/notify, and that all
   atomics required shared memory).

No WAST-runner (`crates/ae-testing`) change is needed; the shipped harness
already supports `thread`/`wait`, shared memory imports, and the 0xFE atomics.

### Residual notes (not WAST-semantic gaps)

- The interpreter's GC struct/array objects live in store-local arenas; the
  `gc::Engine` API separately allocates structs through `ae-gc`. All GC WAST
  semantics are exact, but routing interpreter objects through the `ae-gc`
  collector remains an architectural item rather than a conformance failure.
- Custom page sizes (`limits` flag `0x08`) are outside this task's proposal
  list and are still rejected as malformed limits flags, matching the current
  core binary format.

## Verification after changes

- `CARGO_TARGET_DIR=/tmp/ae-wasm-target cargo test -p ae-wasm --offline`:
  **173 passed, 0 failed** (up from 171; 2 new tests, updated existing ones).
- `CARGO_TARGET_DIR=/tmp/ae-wasm-target cargo clippy -p ae-wasm --all-targets
  --offline -- -D warnings`: clean.
- Formatting checked with `rustfmt --edition 2024 --check` on the three changed
  `ae-wasm` files.
- Not run in this lane: `cargo fmt --all` (other lanes have dirty unrelated
  files; running it would rewrite their work) and WPT `/wasm` (out of this
  lane's task scope).
