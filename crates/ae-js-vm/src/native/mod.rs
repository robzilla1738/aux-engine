//! Core builtins (ECMA-262 §19–§22, §23.2 typed arrays, §24.1 `Map`, §24.2 `Set`, §24.3 `WeakMap`, §24.4 `WeakSet`, §25.1 `ArrayBuffer`, §25.3 `DataView`, §25.4 `JSON`, §27.2 `Promise`, Annex B.2.1–B.2.2).
//!
//! Native ids are stable: they are stored on function cells and restored with the heap.
//! `0` is a bytecode function. Class `[[Call]]` for a base constructor is the one gap
//! represented on the function object.

use crate::bigint::BigInt;
use crate::cell::{
    ITER_MAP_ENTRY, ITER_MAP_KEY, ITER_MAP_VALUE, ITER_SET_ENTRY, ITER_SET_VALUE, JsCell,
    KIND_ARRAY, KIND_BOOL, KIND_DATE, KIND_DOM_IMPLEMENTATION, KIND_DOM_NODE, KIND_ENV, KIND_ERROR,
    KIND_FUNCTION, KIND_NUMBER, KIND_ORDINARY, KIND_STRING, KIND_WEB_STORAGE, Key, Prop,
};
use crate::date;
use crate::exec::NativeRoot;
use crate::exec::dom_nodes_interfaces::HTML_INTERFACES;
use crate::exec::web_url::UrlPart;
use crate::exec::{
    CallMode, CombinatorKind, ConsoleLevel, DomConstructor, Fail, Hint, Interp, PKey, Val, host,
};
use crate::value;
use ae_gc::{Gc, GcBarrierToken, GcError, GcScope, Root};

mod array;
mod bigint;
mod boolean;
mod bootstrap;
mod buffers;
mod collections;
mod date_builtin;
mod define;
mod dispatch;
mod dom_ids;
mod dom_install;
mod dom_install_events;
mod dom_install_nodes;
mod error;
mod function;
mod global;
mod ids;
mod iterators;
mod json;
mod math;
mod number;
mod object;
mod promise;
mod reflect;
mod regexp;
mod shadow_realm;
mod string;
mod symbol;
mod temporal;
mod web_apis;

use self::array::*;
pub(crate) use self::bigint::*;
use self::boolean::*;
pub(crate) use self::bootstrap::*;
use self::buffers::*;
pub(crate) use self::collections::*;
use self::date_builtin::*;
pub(crate) use self::define::*;
pub(crate) use self::dispatch::*;
pub(crate) use self::dom_ids::*;
pub(crate) use self::dom_install::*;
use self::error::*;
use self::function::*;
use self::global::*;
pub(crate) use self::ids::*;
pub(crate) use self::iterators::*;
pub(crate) use self::json::*;
pub(crate) use self::math::*;
use self::number::*;
use self::object::*;
pub(crate) use self::promise::*;
use self::reflect::*;
use self::regexp::*;
use self::shadow_realm::*;
use self::string::*;
pub(crate) use self::symbol::*;
use self::temporal::*;
pub(crate) use self::web_apis::*;

pub(crate) struct Method {
    pub(crate) name: &'static str,
    pub(crate) id: u32,
    pub(crate) length: u32,
}

pub(crate) struct Boot {
    pub global: Root<JsCell>,
    pub lexical: Root<JsCell>,
    pub object_proto: Root<JsCell>,
    pub function_proto: Root<JsCell>,
    pub async_function_proto: Root<JsCell>,
    pub generator_proto: Root<JsCell>,
    pub iterator_helper_proto: Root<JsCell>,
    pub generator_function_proto: Root<JsCell>,
    pub generator_function_ctor: Root<JsCell>,
    pub iterator_proto: Root<JsCell>,
    pub async_generator_proto: Root<JsCell>,
    pub async_generator_function_proto: Root<JsCell>,
    pub async_generator_function_ctor: Root<JsCell>,
    pub async_function_ctor: Root<JsCell>,
    pub array_proto: Root<JsCell>,
    pub string_proto: Root<JsCell>,
    pub number_proto: Root<JsCell>,
    pub boolean_proto: Root<JsCell>,
    pub symbol_proto: Root<JsCell>,
    pub bigint_proto: Root<JsCell>,
    pub error_proto: Root<JsCell>,
    pub type_error_proto: Root<JsCell>,
    pub reference_error_proto: Root<JsCell>,
    pub syntax_error_proto: Root<JsCell>,
    pub range_error_proto: Root<JsCell>,
    pub eval_error_proto: Root<JsCell>,
    pub uri_error_proto: Root<JsCell>,
    pub regexp_proto: Root<JsCell>,
    pub iter_proto: Root<JsCell>,
    pub map_proto: Root<JsCell>,
    pub set_proto: Root<JsCell>,
    pub weak_map_proto: Root<JsCell>,
    pub weak_ref_proto: Root<JsCell>,
    pub disposable_proto: Root<JsCell>,
    pub async_disposable_proto: Root<JsCell>,
    pub final_reg_proto: Root<JsCell>,
    pub weak_set_proto: Root<JsCell>,
    pub array_buffer_proto: Root<JsCell>,
    pub shared_array_buffer_proto: Root<JsCell>,
    pub data_view_proto: Root<JsCell>,
    pub promise_proto: Root<JsCell>,
    pub date_proto: Root<JsCell>,
    pub promise_ctor: Root<JsCell>,
    pub error_ctor: Root<JsCell>,
    pub object_ctor: Root<JsCell>,
    pub aggregate_error_proto: Root<JsCell>,
    pub suppressed_error_proto: Root<JsCell>,
    pub typed_array_proto: Root<JsCell>,
    pub typed_protos: [Root<JsCell>; 12],
    pub symbol_keys: Root<JsCell>,
    pub url_proto: Root<JsCell>,
    pub url_search_params_proto: Root<JsCell>,
    pub url_base: Root<JsCell>,
    /// The realm's `performance` object (WHATWG HTML §8.6).
    pub performance: Root<JsCell>,
    /// The realm's `[SameObject]` `performance.timing` object.
    pub performance_timing: Root<JsCell>,
    /// One-element array retaining the most recent `queueMicrotask` exception.
    pub performance_last_error: Root<JsCell>,
    pub console_counters: Root<JsCell>,
    pub console_timers: Root<JsCell>,
    /// The timer queue root (WHATWG HTML §8.6).
    pub timers: Root<JsCell>,
    /// The `Window`'s animation-frame callback registry.
    pub animation_frames: Root<JsCell>,
}

/// The realm's intrinsic slot order: the canonical list `$262.createRealm`'s
/// eval entry reads to swap a child realm's intrinsics, followed by the typed
/// array prototypes. Expansion must stay in lockstep with
/// `Interp::realm_eval`'s field mapping.
fn intrinsic_slot_handles<'gc>(
    scope: &mut GcScope<'gc>,
    boot: &Boot,
) -> Result<Vec<Gc<'gc, JsCell>>, GcError> {
    let roots = [
        &boot.global,
        &boot.lexical,
        &boot.object_proto,
        &boot.function_proto,
        &boot.async_function_proto,
        &boot.generator_proto,
        &boot.iterator_helper_proto,
        &boot.generator_function_proto,
        &boot.generator_function_ctor,
        &boot.iterator_proto,
        &boot.async_generator_proto,
        &boot.async_generator_function_proto,
        &boot.async_generator_function_ctor,
        &boot.async_function_ctor,
        &boot.array_proto,
        &boot.string_proto,
        &boot.number_proto,
        &boot.boolean_proto,
        &boot.symbol_proto,
        &boot.bigint_proto,
        &boot.error_proto,
        &boot.type_error_proto,
        &boot.reference_error_proto,
        &boot.syntax_error_proto,
        &boot.range_error_proto,
        &boot.eval_error_proto,
        &boot.uri_error_proto,
        &boot.regexp_proto,
        &boot.iter_proto,
        &boot.map_proto,
        &boot.set_proto,
        &boot.weak_map_proto,
        &boot.weak_set_proto,
        &boot.array_buffer_proto,
        &boot.data_view_proto,
        &boot.promise_proto,
        &boot.date_proto,
        &boot.promise_ctor,
        &boot.aggregate_error_proto,
        &boot.typed_array_proto,
    ];
    let mut handles = Vec::with_capacity(REALM_INTRINSIC_SLOTS as usize);
    for root in roots {
        handles.push(scope.handle_from_root::<JsCell>(root)?);
    }
    for typed in &boot.typed_protos {
        handles.push(scope.handle_from_root::<JsCell>(typed)?);
    }
    Ok(handles)
}

use self::dom_install_events::*;
use self::dom_install_nodes::*;
