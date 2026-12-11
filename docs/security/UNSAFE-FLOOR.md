# Unsafe Ledger Floor Attestation (N20)

> `cargo xtask ledger` reports **0 violations** with every Tier 1/2 budget
> exactly equal to its actual count. This file attests that each remaining
> `unsafe` occurrence is irreducible without an architectural redesign, i.e.
> the ledger is at its floor. Any future reduction lowers the budget in
> `security/unsafe-ledger.toml` in the same commit; any increase requires an
> architectural exception with proof artifacts (per `AGENTS.md` rule 2).

Method: `cargo xtask ledger` counts non-comment lines containing the
standalone `unsafe` keyword under each Tier 1/2 crate's `src/` (production
and unit-test code alike). Counts below were re-verified with
`grep -rn` + `cargo xtask ledger` on this branch.

## Floor table

| Crate | Tier | Count | Irreducibility argument |
| --- | --- | --- | --- |
| `ae-gc` | 2 | 18 | 1 `unsafe extern "C"` (POSIX `mmap`/`munmap`/`mprotect`/`madvise` — the cage *is* an OS reservation); 2 `unsafe impl Send/Sync` for `CageMapping` (process-wide reservation handle, required to share across the marker thread); 9 operation sites, each the single strict-provenance pointer formation behind verified bounds/commit/type checks (`ptr_at`, `cell_ref/as_ref`, `init_cell` write, `cell_mut`, `drop_in_place`, `relocate_bytes` copy, `munmap`, `protect_raw`, `advise_free_raw`); 1 `unsafe trait Trace` declaration + 3 structural `Trace` impls (`GcField`, macro-generated leaves, `DomNodeCell`), the user-mandated proof boundary; 1 `WeakRef` non-owning impl. Merging any two would either widen an unsafe block's scope (worse auditability) or remove an OS/safety boundary (unsound). |
| `ae-codegen` | 2 | 9 | 1 `unsafe extern "C"` (pthread/JIT syscalls) + 8 W^X publication sites (`sysconf`, `MAP_JIT` alloc, write/exec transitions, icache invalidate, leaf call, `munmap`) in `wx.rs`. Apple Silicon strict W^X has no safe API; each site is one syscall. |
| `ae-text` | 1 | 26 | 2 `extern "C"` blocks + 24 single FFI call sites in `coretext.rs` (macOS-only Core Text/Core Foundation font enumeration). Each unsafe is one C call by module policy. Reduction path (not taken): none without dropping macOS system-font discovery. |
| `ae-gpu` | 1 | 85 | 85 single-call Objective-C/Metal message sends, shared-memory copies, `dlopen`/`dlsym`, and Vulkan 1.3 calls in the bare-metal HAL. Each is one FFI call behind a validated safe wrapper. |
| `ae-sandbox` | 1 | 10 | 2 `extern "C"` decls + 8 single-syscall sites (`sandbox_init`, `prctl`, `fcntl`/`dup2` fd adoption, `CStr::from_ptr` on the sandbox error buffer). Seatbelt/prctl have no safe API. |
| `ae-embed-ffi` | 1 | 5 | 2 `#[unsafe(no_mangle)]` exports + 3 validated slice/len adoptions for the C ABI (`from_raw_parts`, result write, len write). Minimum for a C ABI surface. |
| `ae-ipc` | 1 | 1 | Single `OwnedFd::from_raw_fd` adopting the validated inherited IPC fd. |
| `ae-js-vm` | 2 | 1 | Single `unsafe impl Trace for JsCell`. |
| `ae-wasm` | 2 | 1 | Single `unsafe impl Trace for WasmStruct`. |

Total: 156 `unsafe` lines across 9 crates; Tier 0 (`#![forbid(unsafe_code)]`)
holds on the remaining 44 crates, enforced by `rustc`.

## Why no reduction on this branch

Consolidating adjacent single-call sites into shared `unsafe` blocks would
*reduce the count while widening each block's scope* — a metric improvement
that harms auditability. The N20 position is that the count metric is
secondary to the invariant "one unsafe block = one audited operation with
one `// SAFETY:` proof", which this tree satisfies (verified: every `unsafe`
line has a `// SAFETY:` comment within the preceding 12 lines, per the
`has_nearby_safety_comment` gate in `xtask/src/ledger.rs`, and `cargo xtask
ledger` passes with 0 violations).

Genuine future reductions (tracked, not claimed): remove `ae-text` FFI on
non-Apple targets via target-gated modules (scanner counts all targets, so
this needs a scanner change first — filed as follow-up); shrink `ae-gpu`
once the Vulkan backend stabilizes behind fewer entry points.
