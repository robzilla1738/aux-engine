# Unsafe Ledger Floor Attestation (N20)

> `cargo xtask ledger` reports **0 violations** with every Tier 1/2 budget
> exactly equal to its actual count. This file attests that each remaining
> `unsafe` occurrence is irreducible without an architectural redesign, i.e.
> the ledger is at its floor. Any future reduction lowers the budget in
> `security/unsafe-ledger.toml` in the same commit; any increase requires an
> architectural exception with proof artifacts (per `AGENTS.md` rule 2).

Method: `cargo xtask ledger` counts non-comment lines containing the
standalone `unsafe` keyword under each Tier 1/2 crate's `src/` (production
and unit-test code alike). Counts below match
`cargo xtask ledger` on December 22, 2026.

## Floor table

| Crate | Tier | Count | Irreducibility argument |
| --- | --- | --- | --- |
| `ae-gc` | 2 | 18 | 1 `unsafe extern "C"` block (POSIX `mmap`/`munmap`/`mprotect`/`madvise`: the cage *is* an OS reservation); 2 `unsafe impl Send/Sync` for `CageMapping` (process-wide reservation handle shared with the marker thread); 10 operation sites, each behind verified bounds, commit and type checks (reserve, address offset, shared and exclusive cell references, cell write, `drop_in_place`, relocation copy, `munmap`, protect, advise-free); 1 `unsafe trait Trace` declaration and 4 structural impls (3 in `rooting.rs`, 1 for the non-owning weak reference), the user-mandated proof boundary. Merging any two would either widen an unsafe block's scope (worse auditability) or remove an OS or safety boundary (unsound). |
| `ae-codegen` | 2 | 9 | All in `wx.rs`: 1 `unsafe extern "C"` block and 8 W^X publication sites (page-size query, mapping, code copy, instruction-cache clear, the macOS `pthread_jit_write_protect_np` toggle, the Linux `mprotect` to read-execute, the leaf function pointer, `munmap`). Executable memory has no safe API on either system. |
| `ae-text` | 1 | 26 | `coretext.rs`, macOS-only Core Text and Core Foundation font enumeration: 2 `extern "C"` blocks, 16 C calls and 8 reads of framework constants. Reduction path (not taken): none without dropping macOS system-font discovery. |
| `ae-gpu` | 1 | 85 | The bare-metal HAL. Metal: 32 (Objective-C message-send wrappers, C calls, shared-memory copies). Vulkan: 53 (`dlopen`/`dlsym`/`dlclose`, Vulkan 1.3 calls, mapped-memory slices). Each sits behind a validated safe wrapper. |
| `ae-appkit` | 1 | 37 | `ffi.rs`, the native macOS window: 7 extern blocks, 20 Objective-C message-send wrappers, 2 runtime lookups, 3 framework constants, 4 Core Foundation and Core Graphics calls, and 1 `task_info` call. |
| `ae-ipc` | 1 | 21 | 2 `OwnedFd::from_raw_fd` adoptions of validated descriptors, and 19 in `shm.rs` for the shared-memory frame ring: POSIX shm create/open/map/close/unlink, descriptor passing with `sendmsg`/`recvmsg`, header reads and writes, and slot slices. |
| `ae-sandbox` | 1 | 10 | 3 extern blocks and 7 sites (`pre_exec`, `fcntl`, `dup2`, `sandbox_init`, `CStr::from_ptr` on the sandbox error buffer, its release, and `prctl`). Seatbelt and prctl have no safe API. |
| `ae-embed-ffi` | 1 | 7 | 4 `#[unsafe(no_mangle)]` exports (version, contract version, eval, host round trip), 1 validated read of the expression bytes, 1 caller-length write and 1 result write. Minimum for this C ABI surface. |
| `ae-js-vm` | 2 | 1 | Single `unsafe impl Trace for JsCell`. |
| `ae-wasm` | 2 | 1 | Single `unsafe impl Trace for WasmStruct`. |

Total: 215 `unsafe` lines across 10 crates; Tier 0 (`#![forbid(unsafe_code)]`)
applies to the other 44 `ae-*` crates and to `xtask`.

## Why the count is not lower

Consolidating adjacent single-call sites into shared `unsafe` blocks would
*reduce the count while widening each block's scope* — a metric improvement
that harms auditability. The N20 position is that the count metric is
secondary to scope: each `unsafe` block holds one audited operation, or one
tightly coupled group of them, with one `// SAFETY:` proof. The
`has_nearby_safety_comment` gate in `xtask/src/ledger.rs` requires that
comment on the same line or in the 11 lines before it, and `cargo xtask
ledger` passes with 0 violations.

Genuine future reductions (tracked, not claimed): remove `ae-text` FFI on
non-Apple targets via target-gated modules (scanner counts all targets, so
this needs a scanner change first — filed as follow-up); shrink `ae-gpu`
once the Vulkan backend stabilizes behind fewer entry points.
