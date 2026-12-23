#![allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::fn_params_excessive_bools,
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::too_many_arguments,
    clippy::single_match_else,
    clippy::match_same_arms,
    clippy::must_use_candidate,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::option_if_let_else,
    clippy::redundant_closure_for_method_calls,
    clippy::cloned_instead_of_copied,
    clippy::implicit_clone,
    clippy::if_not_else,
    clippy::redundant_else,
    clippy::unreadable_literal,
    clippy::match_wildcard_for_single_variants,
    clippy::needless_range_loop,
    clippy::manual_let_else,
    clippy::semicolon_if_nothing_returned,
    clippy::unused_self,
    clippy::redundant_closure,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::needless_collect,
    clippy::map_unwrap_or,
    clippy::wildcard_imports,
    clippy::bool_to_int_with_if,
    clippy::unnecessary_wraps,
    clippy::manual_is_variant_and,
    clippy::useless_conversion,
    clippy::range_plus_one
)]

//! Numeric WebAssembly interpreter and Wasm GC struct allocator.
//!
//! Spec: WebAssembly 3.0 §5 (binary format), §3 (validation), and §4
//! (execution) for types, imports, functions, memories, globals, exports,
//! integer code, and f32/f64 constants, arithmetic, comparisons, unary
//! operators, min, max, copysign, little-endian f32/f64 loads and stores,
//! fixed-width SIMD vectors and their lane-wise integer, floating-point,
//! comparison, conversion, shuffle, and memory operations, non-trapping conversions, reinterpret, non-saturating truncating
//! float-to-int conversions, saturating truncations, `memory.fill`,
//! `memory.copy`, and `memory.init` on every linear memory in the module's
//! memory index space. `data.drop` empties one segment and does not write
//! memory. Active data segments with prefix `0x00` initialize memory 0 at
//! instantiation and are then dropped. Passive segments with prefix `0x01`
//! stay until `memory.init` copies them or `data.drop` empties them. Prefix
//! `0x02` is active on its explicit memory index, which may be nonzero.
//! Memory loads, stores, size, grow, fill, copy, and init select their memory
//! according to WebAssembly 3.0 §5.4.5, §3.4.5, and §4.6.5. The data count
//! section is optional. A present count must equal the number of data segments. A tag section sits
//! after memory and before global. Each tag is attribute `0x00` and a function
//! type with no results. `throw` pops those parameters. A `try_table` catch
//! branches to its label with them. `catch_all` branches with no values.
//! `catch_ref` branches with those parameters and one non-null exnref.
//! Otherwise `throw` traps. `catch_all_ref` branches with one non-null exnref
//! and no payload values. `throw_ref` pops one exnref and rethrows it. A null
//! exnref traps. A `catch_ref` or `catch_all_ref` handler receives that same
//! exnref.
//! `Instance::tag` returns an exported tag's index. An imported
//! tag takes the next tag index, and `ImportValue::Tag` links it.
//! Non-saturating truncations trap when the value is NaN, infinite, or out of
//! range.
//! Saturating truncations do not trap.
//! Funcref tables, `call_indirect`, `return_call`,
//! `return_call_indirect`, `call_ref`, `return_call_ref`, `table.size`,
//! `table.grow`, `table.fill`, `table.init`, `elem.drop`, and `table.copy` run.
//! `return_call` and `return_call_ref` replace the current frame. Instructions
//! after the tail
//! call do not run. `table.size` returns that table's length and does not
//! grow it. `table.grow` appends funcref slots and returns the old length. A
//! negative delta, an overflow, a new length above the table maximum, or a
//! failed reservation returns `-1` and writes nothing. An imported table
//! starts as the host slots. `None` is null and `Some` is a function index.
//! `table.grow` stops at the host maximum.
//! `table.fill` writes a funcref range and does not grow the table.
//! `table.copy` copies slots within or between tables,
//! including an overlapping range, and does not grow it. `elem.drop` empties
//! one segment and does not write the table.
//! Passive element prefix `0x01` is stored and copied only by `table.init`.
//! Prefix `0x02` selects an existing table.
//! Prefix `0x03` is declarative. It is not copied. `table.init` and `elem.drop`
//! reject it. Prefix `0x04` is active on table 0. Each init expression is
//! `ref.func`, nullable `ref.null`, or `global.get` of an immutable nullable funcref. Prefix `0x05` is a passive segment of
//! those expressions. Prefix `0x06` selects an existing table. Prefix `0x07` is declarative. It is not copied.
//! `table.init` and `elem.drop` reject it. Prefixes `0x05`, `0x06`, and `0x07`
//! may be non-null `(ref func)`. `ref.null` does not initialize that segment.
//! `global.get` must be an immutable global of that exact type. `ref.null`
//! writes a null slot on a nullable segment. An
//! element offset `ref.null` stays an unsupported constant expression.
//! An active element segment is dropped after its instantiation copy.
//! The start function runs once after element and data initialization.
//! A trap during that call fails instantiation.
//! `table.get` and `table.set` move a funcref in the selected table and do not
//! grow it. `ref.null` pushes null. `ref.func` pushes a function index.
//! `ref.is_null` returns 1 for a null funcref or a null exnref.
//! `ref.as_non_null` pushes that same reference, and a null traps.
//! `br_on_null` branches only when that reference is null.
//! `br_on_non_null` passes a non-null reference of the same heap to the label
//! and falls through on null. A funcref does not satisfy an exnref operand.
//! Typed `select` may choose a funcref or an exnref. Untyped
//! `select` rejects one.
//! A funcref local starts null. A nullable exnref local starts null. A
//! non-null funcref local and a non-null exnref local are rejected.
//! A nullable funcref global is `ref.null` or an in-range `ref.func`. A
//! non-null funcref global is `ref.func` or an earlier immutable non-null
//! funcref. `ref.null` does not initialize it. A nullable exnref global is
//! `ref.null exn` or an earlier immutable nullable exnref. A non-null exnref
//! global stays rejected. An earlier immutable global of the
//! same type can initialize a later global and an element or data offset. A
//! mutable global cannot. `i32.add`, `i32.sub`, `i32.mul`, and the `i64` forms
//! may combine those constants. The arithmetic wraps. A float const, `ref.null`,
//! `ref.func`, or `0xFB` after the first instruction stays unsupported.
//! `call_ref` and `return_call_ref` call
//! the funcref on the stack. A null traps. A signature mismatch traps.
//! Instructions after `return_call_ref` do not run. A nullable funcref
//! parameter and result are allowed. A non-null funcref parameter and result
//! are allowed. A null does not satisfy a non-null parameter.
//! A nullable exnref parameter and result round-trip through `call`,
//! `call_ref`, `call_indirect`, and `return_call`. A null does not satisfy
//! a non-null exnref parameter or result.
//! Nullable externref values can cross host calls and be stored in locals and
//! globals. Non-null externref parameters, results, and globals are supported.
//! Nullable externref tables store those same host identities. Objects
//! externalized by `extern.convert_any` intern to extern identities in the
//! `1 << 62` range, so embedders should keep host identities small; the
//! interning is authoritative and round-trips object identity exactly.
//! A non-null
//! funcref or externref table has no null default. Active elements must
//! initialize every index in `0..minimum`, and `table.set`, `table.grow`, and
//! `table.fill` reject null. `0x63 0x70` and `0x63 0x6F` stay nullable.
//! Funcref tables may be exported, and `Instance::table` returns its slots
//! (`None` is null, `Some` is a function index). `Instance::extern_table`
//! returns an exported externref table (`None` is null, `Some` is a host identity).
//! `Instance::tag` returns an
//! exported tag's index. An imported tag takes the next tag index, and
//! `ImportValue::Tag` links it.
//! Spec: SPEC.md §15.
//!
//! Struct and array types are decoded. Structs are allocated in `ae-gc`.
//! Memory64 memories (limits flags `0x04` and `0x05`) execute with `i64`
//! address, size, grow, and bulk-memory operands. [`Memory64`] exposes their
//! validated 64-bit limits, growth arithmetic, and checked effective-address
//! arithmetic. Array values, GC opcodes, and machine code are outside this
//! slice. Shared memory types and the atomic instruction encoding are exposed
//! through [`SharedMemoryType`] and [`AtomicInstruction`], with the atomic
//! value semantics in [`AtomicMemory`]. Spec: WebAssembly threads proposal.
//! This crate does not run the WebAssembly specification suite or WPT.

mod binary;
mod error;
mod exec;
mod gc;
mod jit;
mod memory64;
mod module;
mod op;
pub mod simd;
mod threads;
mod types;
mod validate;

pub use ae_codegen::{PeakStats, SmtProof, TargetArch};
pub use error::{Error, Trap};
pub use exec::{
    CallSession, CallStep, HostAbort, ImportValue, Instance, MemoryCoreHandle, SharedGlobal,
    SharedMemory, SharedTable, Store, Value,
};
pub use gc::{
    CanonicalType, Engine, I31Ref, StructInit, StructRef, array_subtype, canonical_type,
    struct_subtype,
};
pub use jit::{OSR_WARMUP_ITERATIONS, WasmJitMode, WasmJitReport};
pub use memory64::{
    MAX_MEMORY64_PAGES, MEMORY64_PAGE_SIZE, Memory64, effective_address, range_fits,
};
pub use module::{Export, ExportKind, Import, ImportKind, Module};
pub use threads::{AtomicAccess, AtomicInstruction, AtomicMemory, RmwOp, SharedMemoryType};
pub use types::{AbstractHeap, FuncType, GlobalType, HeapType, MemType, RefType, ValType};

#[cfg(test)]
mod tests;
