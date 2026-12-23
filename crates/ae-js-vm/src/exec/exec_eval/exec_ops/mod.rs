//! Property, environment, call, and iteration operations.
//!
//! Spec: ECMA-262 §7.1 (conversion), §7.2.14 (`instanceof`), §7.3 (Get, Set, Has),
//! §9.1 (environment records), §10.2 (function objects), §10.3 (`this`),
//! §13.11–§13.15 (operators), §14.7 (iteration), §14.15 (`try`), §22.2 (RegExp),
//! §25.5 (JSON).

mod array_from;
mod array_map;
mod module_runtime;
mod plain_access;

use super::super::exec_run::{
    ChainSeen, advance_string_index, binding_edge, element_edge, fail_gc, json_escape,
    json_escape_units, parse_key, prop_matches, prop_pos_pkey, prop_value_edge, slice_units,
    stored_key, utf16_units, write_slot,
};
use super::super::{
    ABSENT, CallMode, Fail, Frame, Hint, Interp, NO_DST, OwnProperty, PKey, Pending, Phase,
    PropertyDesc, ReMatch, TryRec, Val, VariableEnv, host, link,
};
use crate::bigint::{BigInt, BigIntError};
use crate::cell::{
    BIND_CONST, BIND_LET, BIND_VAR, Binding, ITER_ARR_ENTRY, ITER_ARR_KEY, ITER_MAP_KEY,
    ITER_MAP_VALUE, ITER_RE_MATCHALL, ITER_SET_ENTRY, ITER_SET_VALUE, ITER_TA_ENTRY, ITER_TA_KEY,
    ITER_TA_VALUE, JsCell, KIND_ARGUMENTS, KIND_ARRAY, KIND_ENV, KIND_ERROR, KIND_FUNCTION,
    KIND_HTMLDDA, KIND_ITER, KIND_MAP, KIND_ORDINARY, KIND_PROXY, KIND_REGEXP, KIND_SET,
    KIND_STRING, KIND_TYPED_ARRAY, KIND_WEAK_BOX, KIND_WEAKMAP, KIND_WEAKSET, KIND_WEB_STORAGE,
    Key, MapEntry, Prop, Slot,
};
use crate::name::{Name, UniqueNames};
use crate::native::{
    self, N_BOUND, SYM_ASYNC_ITERATOR, SYM_ITERATOR, SYM_TO_STRING_TAG, SYM_UNSCOPABLES,
    WEAK_SYMBOL_KEYS,
};
use crate::value::{self, TAG_UNINIT};
use ae_gc::{EphemeronMapId, Gc};
use ae_js_bytecode::{
    BIN_ADD, BIN_AND, BIN_BIT_AND, BIN_BIT_OR, BIN_BIT_XOR, BIN_DIV, BIN_EQ, BIN_GT, BIN_GTE,
    BIN_IN, BIN_INSTANCEOF, BIN_LT, BIN_LTE, BIN_MUL, BIN_NE, BIN_NULLISH, BIN_OR, BIN_POW,
    BIN_REM, BIN_SEQ, BIN_SHL, BIN_SHR, BIN_SNE, BIN_SUB, BIN_USHR, CALL_EVAL, CALL_METHOD,
    CALL_NEW, DECL_CONST, DECL_FNNAME, DECL_FUNCTION, DECL_GLOBAL, DECL_LET, DECL_VAR, UN_BITNOT,
    UN_DEC, UN_INC, UN_MINUS, UN_NOT, UN_NUMERIC, UN_PLUS, UN_STR, UN_TYPEOF, UN_VOID,
    compile_script_with_super,
};
use ae_js_syntax::{Stmt, parse_dynamic_function, parse_script_units};
use ae_regex::RegExp;
use icu_normalizer::{ComposingNormalizer, DecomposingNormalizer};
use std::collections::{BTreeSet, HashSet};

mod calls;
mod classes;
mod collections;
mod descriptors;
mod env;
mod exec_ops_tests;
mod generators;
mod ops;
mod props;
mod proxy;
mod regex_json;

use self::env::*;
use self::props::*;

impl<'gc> Interp<'gc> {
    /// `Map.prototype.keys` / `values` / `entries` (ECMA-262 §24.1.3.8, §24.1.3.11, §24.1.3.4).
    pub(crate) fn make_map_iterator(
        &mut self,
        this: Val<'gc>,
        mode: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let target = if mode == ITER_SET_VALUE || mode == ITER_SET_ENTRY {
            self.require_set(this)?
        } else {
            self.require_map(this)?
        };
        let proto = if mode == ITER_SET_VALUE || mode == ITER_SET_ENTRY {
            self.kinded_iter_proto("\u{200c}set-iterator-proto", "Set Iterator")?
        } else {
            self.kinded_iter_proto("\u{200c}map-iterator-proto", "Map Iterator")?
        };
        let proto = proto
            .cell
            .ok_or_else(|| host("iterator proto is not an object"))?;
        let cell = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ITER);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(target));
            cell.set_primitive_id(mode);
            cell
        })?;
        Ok(Val::from_cell(cell))
    }
}
