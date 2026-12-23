//! ShadowRealm (TC39 proposal): realm records, wrapped functions, and the
//! callable-boundary crossing rules.
//!
//! Spec: proposal-shadowrealm §2 (Wrapped Function Exotic Objects) and §3
//! (ShadowRealm Objects). The engine already has positional realm intrinsic
//! swapping for `$262.createRealm().eval`; a ShadowRealm is the same realm
//! record reached through the constructor, and a wrapped function is a native
//! function cell that holds the target callable plus the realm it was created
//! in. Every boundary crossing swaps the intrinsic fields to the realm being
//! entered and swaps back on exit, so prototype identity, error brands, and
//! global lookups stay per-realm without duplicating the heap.

use ae_gc::Gc;
use ae_js_syntax::parse_script_units;

use super::super::exec_run::fail_gc;
use super::super::{CallMode, Fail, Interp, PKey, PropertyDesc, Val, host};
use crate::cell::{JsCell, KIND_FUNCTION, KIND_ORDINARY, KIND_PROXY};

/// Marks ShadowRealm instances. `primitive_id` is unused on ordinary objects,
/// so it doubles as the [[ShadowRealm]] internal-slot brand.
const SHADOW_REALM_BRAND: u32 = 0x5348_0001;

/// Canonical slot count installed by `native::bootstrap`.
const REALM_SLOT_COUNT: u32 = crate::native::REALM_INTRINSIC_SLOTS;

/// Saved positional intrinsic set. Field order mirrors the slot array built by
/// `native::bootstrap`; `install_realm_slots` and this snapshot are the two
/// halves of one swap.
pub(crate) struct SavedIntrinsics<'gc> {
    global: Gc<'gc, JsCell>,
    lexical: Gc<'gc, JsCell>,
    object_proto: Gc<'gc, JsCell>,
    function_proto: Gc<'gc, JsCell>,
    async_function_proto: Gc<'gc, JsCell>,
    generator_proto: Gc<'gc, JsCell>,
    iterator_helper_proto: Gc<'gc, JsCell>,
    generator_function_proto: Gc<'gc, JsCell>,
    async_generator_proto: Gc<'gc, JsCell>,
    async_generator_function_proto: Gc<'gc, JsCell>,
    array_proto: Gc<'gc, JsCell>,
    string_proto: Gc<'gc, JsCell>,
    number_proto: Gc<'gc, JsCell>,
    boolean_proto: Gc<'gc, JsCell>,
    symbol_proto: Gc<'gc, JsCell>,
    bigint_proto: Gc<'gc, JsCell>,
    error_proto: Gc<'gc, JsCell>,
    type_error_proto: Gc<'gc, JsCell>,
    reference_error_proto: Gc<'gc, JsCell>,
    syntax_error_proto: Gc<'gc, JsCell>,
    range_error_proto: Gc<'gc, JsCell>,
    eval_error_proto: Gc<'gc, JsCell>,
    uri_error_proto: Gc<'gc, JsCell>,
    regexp_proto: Gc<'gc, JsCell>,
    iter_proto: Gc<'gc, JsCell>,
    map_proto: Gc<'gc, JsCell>,
    set_proto: Gc<'gc, JsCell>,
    weak_map_proto: Gc<'gc, JsCell>,
    weak_set_proto: Gc<'gc, JsCell>,
    array_buffer_proto: Gc<'gc, JsCell>,
    data_view_proto: Gc<'gc, JsCell>,
    promise_proto: Gc<'gc, JsCell>,
    date_proto: Gc<'gc, JsCell>,
    promise_ctor: Gc<'gc, JsCell>,
    aggregate_error_proto: Gc<'gc, JsCell>,
    typed_protos: [Gc<'gc, JsCell>; 12],
}

impl<'gc> Interp<'gc> {
    fn save_intrinsics(&self) -> SavedIntrinsics<'gc> {
        SavedIntrinsics {
            global: self.global,
            lexical: self.lexical,
            object_proto: self.object_proto,
            function_proto: self.function_proto,
            async_function_proto: self.async_function_proto,
            generator_proto: self.generator_proto,
            iterator_helper_proto: self.iterator_helper_proto,
            generator_function_proto: self.generator_function_proto,
            async_generator_proto: self.async_generator_proto,
            async_generator_function_proto: self.async_generator_function_proto,
            array_proto: self.array_proto,
            string_proto: self.string_proto,
            number_proto: self.number_proto,
            boolean_proto: self.boolean_proto,
            symbol_proto: self.symbol_proto,
            bigint_proto: self.bigint_proto,
            error_proto: self.error_proto,
            type_error_proto: self.type_error_proto,
            reference_error_proto: self.reference_error_proto,
            syntax_error_proto: self.syntax_error_proto,
            range_error_proto: self.range_error_proto,
            eval_error_proto: self.eval_error_proto,
            uri_error_proto: self.uri_error_proto,
            regexp_proto: self.regexp_proto,
            iter_proto: self.iter_proto,
            map_proto: self.map_proto,
            set_proto: self.set_proto,
            weak_map_proto: self.weak_map_proto,
            weak_set_proto: self.weak_set_proto,
            array_buffer_proto: self.array_buffer_proto,
            data_view_proto: self.data_view_proto,
            promise_proto: self.promise_proto,
            date_proto: self.date_proto,
            promise_ctor: self.promise_ctor,
            aggregate_error_proto: self.aggregate_error_proto,
            typed_protos: self.typed_protos,
        }
    }

    /// Installs the intrinsic set recorded by a realm's slots array and returns
    /// the previous set. Callers must pair this with
    /// [`Self::restore_realm_intrinsics`] on every path, including errors.
    pub(crate) fn install_realm_slots(
        &mut self,
        slots: Val<'gc>,
    ) -> Result<SavedIntrinsics<'gc>, Fail<'gc>> {
        let mut loaded: Vec<Gc<'gc, JsCell>> = Vec::with_capacity(REALM_SLOT_COUNT as usize);
        for index in 0..REALM_SLOT_COUNT {
            let value = self.get_str(slots, &index.to_string())?;
            let Some(cell) = value.cell else {
                return Err(host("realm intrinsic slots array is incomplete"));
            };
            loaded.push(cell);
        }
        let saved = self.save_intrinsics();
        self.global = loaded[0];
        self.lexical = loaded[1];
        self.object_proto = loaded[2];
        self.function_proto = loaded[3];
        self.async_function_proto = loaded[4];
        self.generator_proto = loaded[5];
        self.iterator_helper_proto = loaded[6];
        self.generator_function_proto = loaded[7];
        self.async_generator_proto = loaded[10];
        self.async_generator_function_proto = loaded[11];
        self.array_proto = loaded[14];
        self.string_proto = loaded[15];
        self.number_proto = loaded[16];
        self.boolean_proto = loaded[17];
        self.symbol_proto = loaded[18];
        self.bigint_proto = loaded[19];
        self.error_proto = loaded[20];
        self.type_error_proto = loaded[21];
        self.reference_error_proto = loaded[22];
        self.syntax_error_proto = loaded[23];
        self.range_error_proto = loaded[24];
        self.eval_error_proto = loaded[25];
        self.uri_error_proto = loaded[26];
        self.regexp_proto = loaded[27];
        self.iter_proto = loaded[28];
        self.map_proto = loaded[29];
        self.set_proto = loaded[30];
        self.weak_map_proto = loaded[31];
        self.weak_set_proto = loaded[32];
        self.array_buffer_proto = loaded[33];
        self.data_view_proto = loaded[34];
        self.promise_proto = loaded[35];
        self.date_proto = loaded[36];
        self.promise_ctor = loaded[37];
        self.aggregate_error_proto = loaded[38];
        for (index, typed) in loaded[40..52].iter().enumerate() {
            if let Some(slot) = self.typed_protos.get_mut(index) {
                *slot = *typed;
            }
        }
        Ok(saved)
    }

    pub(crate) fn restore_realm_intrinsics(&mut self, saved: SavedIntrinsics<'gc>) {
        self.global = saved.global;
        self.lexical = saved.lexical;
        self.object_proto = saved.object_proto;
        self.function_proto = saved.function_proto;
        self.async_function_proto = saved.async_function_proto;
        self.generator_proto = saved.generator_proto;
        self.iterator_helper_proto = saved.iterator_helper_proto;
        self.generator_function_proto = saved.generator_function_proto;
        self.async_generator_proto = saved.async_generator_proto;
        self.async_generator_function_proto = saved.async_generator_function_proto;
        self.array_proto = saved.array_proto;
        self.string_proto = saved.string_proto;
        self.number_proto = saved.number_proto;
        self.boolean_proto = saved.boolean_proto;
        self.symbol_proto = saved.symbol_proto;
        self.bigint_proto = saved.bigint_proto;
        self.error_proto = saved.error_proto;
        self.type_error_proto = saved.type_error_proto;
        self.reference_error_proto = saved.reference_error_proto;
        self.syntax_error_proto = saved.syntax_error_proto;
        self.range_error_proto = saved.range_error_proto;
        self.eval_error_proto = saved.eval_error_proto;
        self.uri_error_proto = saved.uri_error_proto;
        self.regexp_proto = saved.regexp_proto;
        self.iter_proto = saved.iter_proto;
        self.map_proto = saved.map_proto;
        self.set_proto = saved.set_proto;
        self.weak_map_proto = saved.weak_map_proto;
        self.weak_set_proto = saved.weak_set_proto;
        self.array_buffer_proto = saved.array_buffer_proto;
        self.data_view_proto = saved.data_view_proto;
        self.promise_proto = saved.promise_proto;
        self.date_proto = saved.date_proto;
        self.promise_ctor = saved.promise_ctor;
        self.aggregate_error_proto = saved.aggregate_error_proto;
        self.typed_protos = saved.typed_protos;
    }

    /// The slots array `native::bootstrap` recorded on a realm's global object.
    fn realm_slots_of_global(&mut self, global: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let slots = self
            .scope
            .read_field(global, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("realm record is missing its intrinsic slots"))?;
        Ok(Val::from_cell(slots))
    }

    fn realm_function_proto(
        &mut self,
        global: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let slots = self.realm_slots_of_global(global)?;
        let proto = self.get_str(slots, "3")?;
        proto
            .cell
            .ok_or_else(|| host("realm record is missing %Function.prototype%"))
    }

    /// `GetFunctionRealm` (ECMA-262 §7.3.24): the global object captured by a
    /// callable, following proxy targets (a revoked proxy throws).
    fn function_realm_global(&mut self, function: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(mut cell) = function.cell else {
            return Err(host("ShadowRealm target is not a function"));
        };
        for _ in 0..64 {
            let (kind, revoked) = {
                let guard = self.scope.get(cell).map_err(fail_gc)?;
                (guard.kind(), guard.iter_done())
            };
            let realm = self
                .scope
                .read_field(cell, |object| object.realm())
                .map_err(fail_gc)?;
            if kind == KIND_PROXY {
                if revoked {
                    return Err(self.type_error("Cannot cross the boundary with a revoked proxy"));
                }
                let target = self
                    .scope
                    .read_field(cell, |object| object.target())
                    .map_err(fail_gc)?
                    .ok_or_else(|| {
                        self.type_error("Cannot cross the boundary with a revoked proxy")
                    })?;
                cell = target;
                continue;
            }
            if let Some(global) = realm {
                return Ok(global);
            }
            return Ok(self.global);
        }
        Err(self.type_error("ShadowRealm function realm lookup exceeded its depth"))
    }

    /// Builds a fresh realm record for `new ShadowRealm()` and returns its
    /// intrinsic slots array.
    fn new_realm_slots(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let boot =
            crate::native::bootstrap(&mut self.scope).map_err(|err| host(err.to_string()))?;
        // `bootstrap` records the canonical intrinsic table on the realm
        // global's `target` edge; the ShadowRealm instance holds that table.
        let global = self
            .scope
            .handle_from_root::<JsCell>(&boot.global)
            .map_err(fail_gc)?;
        self.realm_slots_of_global(global)
    }

    /// `ValidateShadowRealmObject` (proposal §3.1.6). The brand lives in
    /// `primitive_id`; the realm record is the instance's `target`.
    fn shadow_realm_slots(&mut self, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Err(self.type_error("Receiver is not a ShadowRealm object"));
        };
        let valid = {
            let guard = self.scope.get(cell).map_err(fail_gc)?;
            guard.kind() == KIND_ORDINARY && guard.primitive_id() == SHADOW_REALM_BRAND
        };
        if !valid {
            return Err(self.type_error("Receiver is not a ShadowRealm object"));
        }
        let slots = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("Receiver is not a ShadowRealm object"))?;
        Ok(Val::from_cell(slots))
    }

    /// `ShadowRealm ( )` (proposal §3.2.1): construct-only, creates an
    /// independent realm, and stores its record on the instance.
    pub(crate) fn shadow_realm_construct(
        &mut self,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Constructor ShadowRealm requires 'new'"));
        }
        let mut proto = None;
        if let Some(target) = new_target.cell {
            let candidate = self.get_str(Val::from_cell(target), "prototype")?;
            if self.is_object(candidate)? {
                proto = candidate.cell;
            }
        }
        let proto = match proto {
            Some(cell) => cell,
            None => {
                let global = self.active_realm_global()?;
                let ctor = self.get_str(Val::from_cell(global), "ShadowRealm")?;
                let intrinsic = self.get_str(ctor, "prototype")?;
                intrinsic
                    .cell
                    .ok_or_else(|| host("%ShadowRealm.prototype% is missing"))?
            }
        };
        let slots = self.new_realm_slots()?;
        let Some(slots_cell) = slots.cell else {
            return Err(host("new realm record has no cell"));
        };
        let instance = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto));
            cell.set_target(token.field(slots_cell));
            cell.set_primitive_id(SHADOW_REALM_BRAND);
            cell
        })?;
        Ok(Val::from_cell(instance))
    }

    /// `ShadowRealm.prototype.evaluate ( sourceText )` (proposal §3.4.1).
    pub(crate) fn shadow_realm_evaluate(
        &mut self,
        this: Val<'gc>,
        source_text: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("ShadowRealm.prototype.evaluate is not a constructor"));
        }
        let slots = self.shadow_realm_slots(this)?;
        let Some(source) = self.primitive_string_units(source_text)? else {
            return Err(self.type_error("ShadowRealm.prototype.evaluate requires a string"));
        };
        // PerformShadowRealmEval step 2: a parse failure is a SyntaxError in
        // the caller realm, before the inner realm is entered.
        parse_script_units(&source, false)
            .map_err(|err| self.source_error(err.is_stack_exhausted(), &err.to_string()))?;
        let caller_global = self.active_realm_global()?;
        let saved = self.install_realm_slots(slots)?;
        // The eval frame has no callee of its own, so the running realm for
        // function creation and error branding is the eval realm — not the
        // caller's `evaluate` builtin still on the native stack.
        let saved_callees = std::mem::take(&mut self.native_callees);
        let result = self.perform_eval(source_text, false, false);
        self.native_callees = saved_callees;
        self.restore_realm_intrinsics(saved);
        match result {
            Ok(value) => self.get_wrapped_value(caller_global, value),
            // Any abrupt completion while the inner realm ran — including a
            // later parse failure such as `eval("...")` — becomes a TypeError
            // associated with the caller realm (proposal §3.1.3 step 15).
            Err(Fail::Throw(_)) => Err(self.type_error("ShadowRealm evaluate threw")),
            Err(fail) => Err(fail),
        }
    }

    /// `ShadowRealm.prototype.importValue ( specifier, exportName )`
    /// (proposal §3.4.2 / §3.1.4). The module is loaded with the shipped
    /// dynamic-import loader inside the ShadowRealm, then the export is read
    /// through `onFulfilled` in the caller realm.
    pub(crate) fn shadow_realm_import_value(
        &mut self,
        this: Val<'gc>,
        specifier: Val<'gc>,
        export_name: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("ShadowRealm.prototype.importValue is not a constructor"));
        }
        let slots = self.shadow_realm_slots(this)?;
        let specifier = self.to_string(specifier)?;
        let Some(export_name) = self.primitive_string(export_name)? else {
            return Err(
                self.type_error("ShadowRealm.prototype.importValue requires a string exportName")
            );
        };
        let caller_global = self.active_realm_global()?;
        let caller_global_root = self.root_cell(caller_global);
        // Resolve relative specifiers against the running script or module.
        let referrer = self.import_referrer()?;
        let saved = self.install_realm_slots(slots)?;
        let inner = self.new_async_promise()?;
        let inner_root = self.root_cell(inner);
        // Module evaluation runs nested inside this native call. It rewrites
        // the interpreter's environment stack as it links and evaluates the
        // imported module, so the caller's stack has to be reinstated exactly
        // — an `await` in the calling module captures it.
        let saved_callee_roots: Vec<_> = std::mem::take(&mut self.native_callees)
            .into_iter()
            .map(|c| self.root_cell(c))
            .collect();
        let envs_snapshot = self.envs.clone();
        let saved_env_roots: Vec<_> = envs_snapshot
            .into_iter()
            .map(|c| self.root_cell(c))
            .collect();
        let saved_lexical_root = self.root_cell(self.lexical);
        let saved_module_this = self.module_this;
        let loaded = self.run_dynamic_import(
            inner,
            &referrer,
            &specifier,
            0,
            crate::module_rec::ModuleType::Source,
        );
        self.envs = saved_env_roots.into_iter().map(|r| r.get(self)).collect();
        self.lexical = saved_lexical_root.get(self);
        self.module_this = saved_module_this;
        self.native_callees = saved_callee_roots
            .into_iter()
            .map(|r| r.get(self))
            .collect();
        self.restore_realm_intrinsics(saved);
        loaded?;
        // `restore_realm_intrinsics` already reinstated the caller's lexical
        // root; the explicit assignment above keeps the environment stack and
        // lexical root consistent even if the import path changed them.
        let caller_global = caller_global_root.get(self);
        let function_proto = self.realm_function_proto(caller_global)?;
        let inner = inner_root.get(self);
        let on_fulfilled = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(crate::native::N_SHADOW_EXPORT_GETTER);
            cell.set_length(1.0);
            cell.set_realm(token.field(caller_global));
            cell.assign_text(&export_name);
            cell
        })?;
        let on_rejected = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(function_proto));
            cell.set_native_id(crate::native::N_SHADOW_IMPORT_ERROR);
            cell.set_length(1.0);
            cell.set_realm(token.field(caller_global));
            cell
        })?;
        // `PerformPromiseThen` with a caller-realm promise capability.
        let result = self.shadow_capability_then(
            Val::from_cell(inner),
            Val::from_cell(on_fulfilled),
            Val::from_cell(on_rejected),
        )?;
        Ok(result)
    }

    /// `ExportGetter` (proposal §3.1.4.1): reject an absent export and wrap
    /// the exported value into the caller realm.
    pub(crate) fn shadow_export_getter(
        &mut self,
        callee: Val<'gc>,
        exports: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(callee) = callee.cell else {
            return Err(host("export getter without a callee"));
        };
        let export = self.scope.get(callee).map_err(fail_gc)?.text().to_owned();
        let caller_global = self
            .scope
            .read_field(callee, |cell| cell.realm())
            .map_err(fail_gc)?
            .ok_or_else(|| host("export getter realm is missing"))?;
        if !self.own_has(exports, &PKey::Str(export.as_str().into()))? {
            return Err(self.type_error("ShadowRealm importValue export was not found"));
        }
        let value = self.get_str(exports, &export)?;
        self.get_wrapped_value(caller_global, value)
    }

    /// `ImportValueError` (proposal §3.1.4.2): every rejection surfaces as a
    /// TypeError in the caller realm.
    pub(crate) fn shadow_import_error(
        &mut self,
        _callee: Val<'gc>,
        _reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        Err(self.type_error("ShadowRealm importValue rejected"))
    }

    /// `GetWrappedValue` (proposal §3.1.5): primitives cross unchanged,
    /// callables become wrapped functions, and every other object is a
    /// TypeError.
    fn get_wrapped_value(
        &mut self,
        caller_global: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // Primitive strings are heap cells in this engine; `is_object` is the
        // language-level test, so they cross unchanged along with immediates.
        if !self.is_object(value)? {
            return Ok(value);
        }
        if !self.is_callable(value)? {
            return Err(
                self.type_error("ShadowRealm boundary value is not a primitive or callable")
            );
        }
        let Some(cell) = value.cell else {
            return Ok(value);
        };
        self.wrapped_function_create(caller_global, cell)
    }

    /// `WrappedFunctionCreate` (proposal §3.1.1).
    fn wrapped_function_create(
        &mut self,
        caller_global: Gc<'gc, JsCell>,
        target: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let caller_function_proto = self.realm_function_proto(caller_global)?;
        let wrapper = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_FUNCTION);
            cell.set_proto(token.field(caller_function_proto));
            cell.set_native_id(crate::native::N_WRAPPED_FUNCTION);
            cell.set_target(token.field(target));
            cell.set_realm(token.field(caller_global));
            cell
        })?;
        let wrapper_val = Val::from_cell(wrapper);
        self.copy_name_and_length(wrapper_val, Val::from_cell(target))?;
        Ok(wrapper_val)
    }

    /// `CopyNameAndLength` (proposal §3.1.2). Reads happen in the target's
    /// realm; any abrupt completion is reported as a TypeError in the realm
    /// creating the wrapper.
    fn copy_name_and_length(
        &mut self,
        wrapper: Val<'gc>,
        target: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let target_global = self.function_realm_global(target)?;
        let slots = self.realm_slots_of_global(target_global)?;
        let saved = self.install_realm_slots(slots)?;
        let measured = self.measure_name_and_length(target);
        self.restore_realm_intrinsics(saved);
        let (length, name) = match measured {
            Ok(pair) => pair,
            Err(Fail::Throw(_)) => {
                return Err(
                    self.type_error("ShadowRealm wrapped function has unreadable name or length")
                );
            }
            Err(fail) => return Err(fail),
        };
        self.define_data(wrapper, "length", Val::number(length))?;
        let name = self.new_string(&name)?;
        self.define_data(wrapper, "name", name)?;
        Ok(())
    }

    fn measure_name_and_length(&mut self, target: Val<'gc>) -> Result<(f64, String), Fail<'gc>> {
        let length_key = PKey::Str("length".into());
        let mut length = 0.0;
        if self.own_has(target, &length_key)? {
            let target_len = self.get_str(target, "length")?;
            if let Some(number) = self.as_number(target_len) {
                length = if number.is_nan() {
                    0.0
                } else if number == f64::INFINITY {
                    f64::INFINITY
                } else if number == f64::NEG_INFINITY {
                    0.0
                } else {
                    number.trunc().max(0.0)
                };
            }
        }
        let target_name = self.get_str(target, "name")?;
        let name = self.primitive_string(target_name)?.unwrap_or_default();
        Ok((length, name))
    }

    fn define_data(
        &mut self,
        object: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let created = self.define_own_property(
            object,
            &PKey::Str(key.into()),
            PropertyDesc {
                value: Some(value),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(true),
                getter: None,
                setter: None,
            },
        )?;
        if created {
            Ok(())
        } else {
            Err(host("cannot install wrapped function property"))
        }
    }

    /// `[[Call]]` of a wrapped function (proposal §2.1): wrap the receiver and
    /// arguments into the target realm, call there, wrap the result back.
    pub(crate) fn wrapped_function_call(
        &mut self,
        callee: Val<'gc>,
        this: Val<'gc>,
        args: &[Val<'gc>],
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A wrapped function is not a constructor"));
        }
        let Some(callee_cell) = callee.cell else {
            return Err(host("wrapped function call without a callee"));
        };
        let (target, caller_global) = {
            let target = self
                .scope
                .read_field(callee_cell, |cell| cell.target())
                .map_err(fail_gc)?;
            let realm = self
                .scope
                .read_field(callee_cell, |cell| cell.realm())
                .map_err(fail_gc)?;
            (target, realm)
        };
        let Some(target) = target else {
            return Err(host("wrapped function without a target"));
        };
        let caller_global = caller_global.unwrap_or(self.global);
        let target_val = Val::from_cell(target);
        let target_global = self.function_realm_global(target_val)?;
        let wrapped_this = self.get_wrapped_value(target_global, this)?;
        let mut wrapped_args = Vec::with_capacity(args.len());
        for arg in args {
            wrapped_args.push(self.get_wrapped_value(target_global, *arg)?);
        }
        let slots = self.realm_slots_of_global(target_global)?;
        let saved = self.install_realm_slots(slots)?;
        let result = self.call_value(target_val, wrapped_this, &wrapped_args, CallMode::Call);
        self.restore_realm_intrinsics(saved);
        match result {
            Ok(value) => self.get_wrapped_value(caller_global, value),
            Err(Fail::Throw(_)) => Err(self.type_error("ShadowRealm wrapped function threw")),
            Err(fail) => Err(fail),
        }
    }
}
