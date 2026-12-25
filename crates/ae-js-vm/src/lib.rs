#![allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::similar_names,
    clippy::many_single_char_names,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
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
    clippy::struct_field_names,
    clippy::trivially_copy_pass_by_ref,
    clippy::return_self_not_must_use,
    clippy::bool_to_int_with_if,
    clippy::unnecessary_wraps,
    clippy::range_plus_one,
    clippy::float_cmp
)]

//! Tier 0 JavaScript interpreter.
//!
//! Spec: ECMA-262 §6.1 (types), §7 (abstract operations), §9.1 (environments),
//! §10.2 (functions), §13–§15 (evaluation), §19–§22 (core builtins), Annex B.2.
//! Values are NaN-boxed. Objects live in the `ae-gc` cage; a slot's compressed
//! bits are rebuilt from its [`ae_gc::GcField`] after a moving collection.
//!
//! Promise objects (ECMA-262 §27.2) are present for the constructor,
//! `then`/`catch`/`finally`, `Promise.resolve`, and `Promise.reject`. Reaction
//! and thenable jobs use the realm's FIFO microtask checkpoint after the
//! outermost script. Modules, `async`, generators, `Proxy`, `Intl`, `Date`,
//! `SharedArrayBuffer`, `Atomics`, and `Temporal` are present in this tier.

//! Host rejection tracking is also absent. The full promise combinator surface
//! (`Promise.all`, `allSettled`, `any`, `race`, `try`, `withResolvers`,
//! `Promise.prototype.finally`, and `AggregateError`) is installed following
//! ECMA-262 §27.2.4–5 and §20.5.7. `SpeciesConstructor` reads the installed
//! `%Symbol.species%` key following ECMA-262 §7.3.22, and `%Promise%` carries
//! the spec species getter.
//! Typed-array `map`, `filter`, `slice`, and `subarray` use
//! the receiver's constructor. `from`, `of`,
//! `reduce`, `reduceRight`, `sort`, `find`, `findIndex`, `some`, `every`,
//! `keys`, `entries`, `findLast`, `findLastIndex`, `copyWithin`, `lastIndexOf`,
//! `toReversed`, `toSorted`, and `with` are present. `toReversed`, `toSorted`,
//! and `with` keep the same element type. `DataView` and the eleven typed-array kinds,
//! including `BigInt64Array` and `BigUint64Array`, are present.
//! Direct and indirect `eval` are implemented within the Tier 0 environment model
//! (ECMA-262 §19.2.1–19.2.1.1). An x86-64 or executing JIT is absent. The arm64
//! image from `ae-jit-masm` is not mapped or run.

mod bigint;
mod bindings;
mod buffer;
mod cell;
mod collection_snapshot;
mod date;
mod exec;
pub mod frame;
mod import_map;
mod intl;
mod module_rec;
mod name;

mod native;
mod regex_cache;
mod temporal;
mod value;
mod webidl_rt;

pub use exec::{
    ConsoleHost, ConsoleLevel, ConsoleRecord, EvalOutcome, FetchEvent, FetchHost, FetchId,
    HostCompositionData, HostFetchHead, HostFetchRequest, HostFetchResponse, HostFocusData,
    HostInputEventData, HostInputModifiers, HostKeyData, HostMouseData, HostMouseEvent,
    HostPointerData, HostPointerSample, HostTouchData, HostTouchPoint, HostWheelData, Realm,
    RealmSnapshot, TimerOutcome, VmError,
};

pub use exec::jit;

pub use exec::indexeddb::IdbHost;

mod dom_host;
pub use self::dom_host::*;

/// Small cage for tests. Two nursery chunks hold the expanded intrinsic surface;
/// the reservation still clears the guard page.
#[cfg(test)]
fn test_config() -> ae_gc::GcConfig {
    ae_gc::GcConfig {
        reserved_bytes: 64 * ae_gc::cage::CAGE_CHUNK_SIZE,
        nursery_semi_space_bytes: 2 * ae_gc::cage::CAGE_CHUNK_SIZE,
        tenure_age: 2,
    }
}

#[cfg(test)]
mod abrupt_call_args_tests;
#[cfg(test)]
mod dom_tests;
#[cfg(test)]
mod gc_native_root_tests;
#[cfg(test)]
mod language_edge_tests;
#[cfg(test)]
mod language_edge_tests_round_two;
#[cfg(test)]
mod regexp_duplicate_named_group_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod webidl_contract_tests;
