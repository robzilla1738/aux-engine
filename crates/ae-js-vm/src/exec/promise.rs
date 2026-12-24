//! Promise objects and promise jobs.
//!
//! Spec: ECMA-262 §27.2.1 (promise abstract operations), §27.2.2 (promise jobs),
//! §27.2.3.1 (`Promise` constructor), §27.2.4.1–9 (`all`, `allSettled`, `any`,
//! `race`, `reject`, `resolve`, `try`, `withResolvers`), §27.2.5.1 (`catch`),
//! §27.2.5.3 (`finally`), §27.2.5.4 (`then`), and §27.2.5.4.1
//! (`PerformPromiseThen`). The combinator iteration loops follow the current
//! `PerformPromiseAll` / `PerformPromiseAllSettled` / `PerformPromiseAny` /
//! `PerformPromiseRace` abstract operations, including exact `IteratorStep`,
//! `IteratorStepValue`, and `IteratorClose` completion semantics (ECMA-262
//! §7.4.4, §7.4.9–11). `SpeciesConstructor` reads the installed `%Symbol.species%`
//! key exactly as specified by ECMA-262 §7.3.22, including the `undefined`/`null`
//! default-constructor fallback and the constructor check for every other value.

use ae_gc::cage::CompressedPtr;
use ae_gc::{Gc, GcBarrierToken};

use super::exec_run::{fail_gc, write_slot};
use super::{
    CallMode, Fail, Frame, Interp, Microtask, NO_DST, PKey, Pending, Phase, PropertyDesc, TryRec,
    Val, host,
};
use crate::cell::{
    Element, JsCell, KIND_ASYNC_CONTINUATION, KIND_ENV, KIND_FUNCTION, KIND_GENERATOR,
    KIND_ORDINARY, KIND_PROMISE, KIND_PROMISE_CAPABILITY, KIND_PROMISE_COMBINATOR,
    KIND_PROMISE_ELEMENT, KIND_PROMISE_RESOLVING, PromiseReaction, Slot,
};
use crate::native::{
    N_ADISP_STEP_FULFILL, N_ADISP_STEP_REJECT, N_AGEN_RETURN_DRIVE_FULFILL,
    N_AGEN_RETURN_DRIVE_REJECT, N_AGEN_RETURN_FULFILL, N_AGEN_YIELD_FULFILL, N_AGEN_YIELD_REJECT,
    N_ASYNC_RESUME_FULFILL, N_ASYNC_RESUME_REJECT, N_MODULE_EVAL_FULFILLED, N_MODULE_EVAL_REJECTED,
    N_PROMISE_ALL_ELEMENT, N_PROMISE_ANY_ELEMENT, N_PROMISE_CAPABILITY_EXECUTOR,
    N_PROMISE_FINALLY_CATCH, N_PROMISE_FINALLY_THEN, N_PROMISE_REASON_THROWER,
    N_PROMISE_REJECT_FUNCTION, N_PROMISE_RESOLVE_FUNCTION, N_PROMISE_SETTLED_FULFILL_ELEMENT,
    N_PROMISE_SETTLED_REJECT_ELEMENT, N_PROMISE_VALUE_THUNK, SYM_SPECIES,
};
use crate::value;

const PROMISE_PENDING: u32 = 0;
const PROMISE_FULFILLED: u32 = 1;
const PROMISE_REJECTED: u32 = 2;

/// Which combinator static the shared shell is performing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CombinatorKind {
    All,
    AllSettled,
    Any,
    Race,
}

/// One spec Iterator Record (ECMA-262 §7.4.1): the iterator object, the
/// `[[NextMethod]]` captured once at record creation, and the `[[Done]]` flag.
pub(crate) struct IterRecord<'gc> {
    iterator: Val<'gc>,
    next: Val<'gc>,
    done: bool,
}

#[derive(Clone, Copy)]
struct ReactionSnap {
    handler_imm: u64,
    handler_raw: u32,
    capability_raw: u32,
}

struct ResolvingFunctions<'gc> {
    resolve: Val<'gc>,
    reject: Val<'gc>,
}

// 3.0: try records carry the argument-stack and mark depths of their `Try`.
const CONT_MAGIC: f64 = 3.0;

/// One try record as a continuation serializes it: `start_pc`, `catch_pc`,
/// `finally_pc`, `end_pc`, then the frame-relative environment length,
/// argument-stack length and mark length, and the phase tag.
type SavedTryRec = (u32, u32, u32, u32, usize, usize, usize, u32);
const CONT_STRICT: u32 = 1;
const CONT_DERIVED: u32 = 2;
const CONT_CONSTRUCTING: u32 = 4;
const CONT_THIS_UNINIT: u32 = 8;
const CONT_FIRST_ENV: u32 = 16;
const CONT_SUSPENDED: u32 = 32;

fn cont_put<'a>(cell: &mut JsCell, token: &GcBarrierToken<'a>, index: &mut u32, value: Val<'a>) {
    let mut element = Element::default();
    write_slot(token, &mut element.slot, value);
    cell.elements_map_mut().insert(*index, element);
    *index = index.saturating_add(1);
}

fn cont_num<'gc>(value: usize) -> Val<'gc> {
    Val::number(value as f64)
}

fn cont_u32<'gc>(value: u32) -> Val<'gc> {
    Val::number(f64::from(value))
}

impl<'gc> Interp<'gc> {
    /// `Promise ( executor )` (ECMA-262 §27.2.3.1). The executor is called
    /// synchronously; an abrupt executor completion rejects the new promise.
    pub(crate) fn promise_constructor(
        &mut self,
        executor: Val<'gc>,
        construct: bool,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if !construct {
            return Err(self.type_error("Promise constructor cannot be invoked without 'new'"));
        }
        if !self.is_callable(executor)? {
            return Err(self.type_error("Promise resolver is not a function"));
        }
        self.with_native_roots(|vm| {
            let executor = vm.root_native(executor);
            let promise = vm.new_promise_object(new_target)?;
            let promise = vm.root_native(promise);
            let resolving = vm.create_resolving_functions(promise.get(vm))?;
            let resolve = vm.root_native(resolving.resolve);
            let reject = vm.root_native(resolving.reject);
            let completion = vm.call_value(
                executor.get(vm),
                Val::undef(),
                &[resolve.get(vm), reject.get(vm)],
                CallMode::Call,
            );
            match completion {
                Ok(_) => {}
                Err(Fail::Throw(reason)) => {
                    let reason = vm.root_native(reason);
                    vm.call_value(
                        reject.get(vm),
                        Val::undef(),
                        &[reason.get(vm)],
                        CallMode::Call,
                    )?;
                }
                Err(fail @ Fail::Host(_)) => return Err(fail),
            }
            Ok(promise.get(vm))
        })
    }

    /// `Promise.resolve ( x )` and `PromiseResolve ( C, x )`
    /// (ECMA-262 §27.2.4.7 and §27.2.4.7.1).
    pub(crate) fn promise_static_resolve(
        &mut self,
        constructor: Val<'gc>,
        value: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.resolve is not a constructor"));
        }
        if !self.is_object(constructor)? {
            return Err(self.type_error("Promise.resolve called on a non-object receiver"));
        }
        self.promise_resolve_op(constructor, value)
    }

    /// `PromiseResolve ( C, x )` (ECMA-262 §27.2.4.7.1). A promise whose
    /// `"constructor"` property is `C` is returned unchanged; every other value
    /// is wrapped through a fresh capability of `C`.
    pub(crate) fn promise_resolve_op(
        &mut self,
        constructor: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let constructor = vm.root_native(constructor);
            let value = vm.root_native(value);
            if vm.is_promise(value.get(vm))? {
                let value_constructor = vm.get_str(value.get(vm), "constructor")?;
                if vm.strict_eq(value_constructor, constructor.get(vm))? {
                    return Ok(value.get(vm));
                }
            }
            let capability = vm.new_promise_capability(constructor.get(vm))?;
            let capability = vm.root_native(Val::from_cell(capability));
            let capability_cell = capability
                .get(vm)
                .cell
                .ok_or_else(|| host("promise capability is not an object"))?;
            let (promise, resolve, _) = vm.capability_parts(capability_cell)?;
            let promise = vm.root_native(promise);
            let resolve = vm.root_native(resolve);
            vm.call_value(
                resolve.get(vm),
                Val::undef(),
                &[value.get(vm)],
                CallMode::Call,
            )?;
            Ok(promise.get(vm))
        })
    }

    /// A fresh rejected promise carrying `reason`.
    pub(crate) fn promise_reject_value(&mut self, reason: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let constructor = Val::from_cell(self.promise_ctor);
        let capability = self.new_promise_capability(constructor)?;
        let (promise, _, reject) = self.capability_parts(capability)?;
        self.call_value(reject, Val::undef(), &[reason], CallMode::Call)?;
        Ok(promise)
    }

    /// `%AsyncIteratorPrototype%[@@asyncDispose]` (ECMA-262 §27.1.3.1):
    /// an async function whose completion is the awaited `return` result.
    pub(crate) fn async_iter_dispose(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        if !self.is_object(this)? {
            let reason = self.type_error("AsyncIterator dispose on incompatible receiver");
            if let Fail::Throw(reason) = reason {
                return self.promise_reject_value(reason);
            }
        }
        let method = match self.get_str(this, "return") {
            Ok(method) => method,
            Err(Fail::Throw(reason)) => return self.promise_reject_value(reason),
            Err(fail) => return Err(fail),
        };
        if self.is_undefined(method) {
            return self.promise_resolve_op(intrinsic, Val::undef());
        }
        if !self.is_callable(method)? {
            let reason = self.type_error("AsyncIterator return is not callable");
            if let Fail::Throw(reason) = reason {
                return self.promise_reject_value(reason);
            }
        }
        match self.call_value(method, this, &[], CallMode::Call) {
            Ok(value) => self.promise_resolve_op(intrinsic, value),
            Err(Fail::Throw(reason)) => self.promise_reject_value(reason),
            Err(fail) => Err(fail),
        }
    }

    /// Wrap a sync iterator as an async-from-sync iterator (ECMA-262 §27.1.4).
    pub(crate) fn async_from_sync_iterator(
        &mut self,
        sync_iter: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(iter_cell) = sync_iter.cell else {
            return Err(self.type_error("sync iterator is not an object"));
        };
        let proto = self.afs_proto()?;
        let Some(proto_cell) = proto.cell else {
            return Err(host("async-from-sync prototype missing"));
        };
        let obj = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_ORDINARY);
            cell.set_proto(token.field(proto_cell));
            cell.set_target(token.field(iter_cell));
            cell
        })?;
        Ok(Val::from_cell(obj))
    }

    fn afs_proto(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        const KEY: &str = "\u{200c}async-from-sync";
        let root = Val::from_cell(self.global);
        let existing = self.get_str(root, KEY)?;
        if self.is_object(existing)? {
            return Ok(existing);
        }
        let proto = self.new_object()?;
        let function_proto = self.function_proto;
        let mut install = |name: &str, id: u32| -> Result<(), Fail<'gc>> {
            let function = self.alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_FUNCTION);
                cell.set_proto(token.field(function_proto));
                cell.set_native_id(id);
                cell.set_length(1.0);
                cell.assign_name(name);
                cell
            })?;
            self.create_data_str(proto, name, Val::from_cell(function))
        };
        install("next", crate::native::N_AFS_NEXT)?;
        install("return", crate::native::N_AFS_RETURN)?;
        install("throw", crate::native::N_AFS_THROW)?;
        self.define_own_property(
            root,
            &PKey::Str(KEY.into()),
            PropertyDesc {
                value: Some(proto),
                writable: Some(false),
                enumerable: Some(false),
                configurable: Some(false),
                getter: None,
                setter: None,
            },
        )?;
        Ok(proto)
    }

    /// `%AsyncFromSyncIteratorPrototype%` next/return/throw (ECMA-262 §27.1.4.2).
    pub(crate) fn afs_invoke(
        &mut self,
        this: Val<'gc>,
        method_name: &str,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        let capability = self.new_promise_capability(intrinsic)?;
        let (promise, resolve, reject) = self.capability_parts(capability)?;
        let iterator = match self.afs_sync_iterator(this) {
            Ok(iterator) => iterator,
            Err(Fail::Throw(error)) => {
                self.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
                return Ok(promise);
            }
            Err(fail) => return Err(fail),
        };
        let method = match self.get_str(iterator, method_name) {
            Ok(method) => method,
            Err(Fail::Throw(error)) => {
                self.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
                return Ok(promise);
            }
            Err(fail) => return Err(fail),
        };
        if self.is_nullish(method) {
            if method_name == "return" {
                let value = args.first().copied().unwrap_or_else(Val::undef);
                let done = self.iter_result(value, true)?;
                self.call_value(resolve, Val::undef(), &[done], CallMode::Call)?;
                return Ok(promise);
            }
            // No sync `throw` method: close the sync iterator with a normal
            // completion first so it can clean up — a close failure replaces
            // the mandated TypeError (ECMA-262 §27.1.4.2.3 steps 7.a–7.g).
            let error = match self.afs_close_normal(iterator)? {
                Some(close_error) => close_error,
                None => match self.type_error("sync iterator method is missing") {
                    Fail::Throw(error) => error,
                    fail => return Err(fail),
                },
            };
            self.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
            return Ok(promise);
        }
        if !self.is_callable(method)? {
            let error = match self.type_error("sync iterator method is not callable") {
                Fail::Throw(error) => error,
                fail => return Err(fail),
            };
            self.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
            return Ok(promise);
        }
        let close_on_rejection = method_name != "return";
        let result = self.call_value(method, iterator, args, CallMode::Call);
        match result {
            Ok(result) => self.afs_continuation(result, capability, iterator, close_on_rejection),
            Err(Fail::Throw(error)) => {
                self.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
                Ok(promise)
            }
            Err(fail) => Err(fail),
        }
    }

    /// `IteratorClose` (ECMA-262 §7.4.6) driven by a normal completion: the
    /// method is looked up once, an abrupt lookup or call is returned to the
    /// caller, and a non-object close result is the mandated `TypeError`.
    /// `Ok(None)` means the close itself succeeded.
    fn afs_close_normal(&mut self, iterator: Val<'gc>) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let method = match self.get_str(iterator, "return") {
            Ok(method) => method,
            Err(Fail::Throw(error)) => return Ok(Some(error)),
            Err(fail) => return Err(fail),
        };
        if self.is_nullish(method) {
            return Ok(None);
        }
        if !self.is_callable(method)? {
            let error = match self.type_error("iterator return method is not callable") {
                Fail::Throw(error) => error,
                fail => return Err(fail),
            };
            return Ok(Some(error));
        }
        let result = match self.call_value(method, iterator, &[], CallMode::Call) {
            Ok(result) => result,
            Err(Fail::Throw(error)) => return Ok(Some(error)),
            Err(fail) => return Err(fail),
        };
        if !self.is_object(result)? {
            let error = match self.type_error("Iterator close returned a non-object") {
                Fail::Throw(error) => error,
                fail => return Err(fail),
            };
            return Ok(Some(error));
        }
        Ok(None)
    }

    /// `IteratorClose` (ECMA-262 §7.4.6) driven by an existing throw
    /// completion: the incoming reason is never masked by a protocol
    /// violation, but an abrupt `return` lookup or call replaces it.
    fn afs_close_throw(
        &mut self,
        iterator: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let iterator = vm.root_native(iterator);
            let reason = vm.root_native(reason);
            let method = match vm.get_str(iterator.get(vm), "return") {
                Ok(method) => method,
                Err(Fail::Throw(error)) => return Ok(error),
                Err(fail) => return Err(fail),
            };
            if vm.is_nullish(method) {
                return Ok(reason.get(vm));
            }
            if !vm.is_callable(method)? {
                let error = match vm.type_error("iterator return method is not callable") {
                    Fail::Throw(error) => error,
                    fail => return Err(fail),
                };
                return Ok(error);
            }
            let method = vm.root_native(method);
            match vm.call_value(method.get(vm), iterator.get(vm), &[], CallMode::Call) {
                Ok(_) => Ok(reason.get(vm)),
                Err(Fail::Throw(error)) => Ok(error),
                Err(fail) => Err(fail),
            }
        })
    }

    fn afs_sync_iterator(&mut self, this: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(cell) = this.cell else {
            return Err(self.type_error("async-from-sync method called on a non-object"));
        };
        let iter = self
            .scope
            .read_field(cell, |object| object.target())
            .map_err(fail_gc)?
            .ok_or_else(|| self.type_error("async-from-sync iterator is missing"))?;
        Ok(Val::from_cell(iter))
    }

    /// `AsyncFromSyncIteratorContinuation` (ECMA-262 §27.1.4.4).
    fn afs_continuation(
        &mut self,
        result: Val<'gc>,
        capability: Gc<'gc, JsCell>,
        iterator: Val<'gc>,
        close_on_rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (promise, _, reject) = self.capability_parts(capability)?;
        let reject_now = |vm: &mut Self, error: Val<'gc>| -> Result<Val<'gc>, Fail<'gc>> {
            let (_, _, reject) = vm.capability_parts(capability)?;
            vm.call_value(reject, Val::undef(), &[error], CallMode::Call)?;
            Ok(promise)
        };
        if !self.is_object(result)? {
            let error = match self.type_error("Iterator result is not an object") {
                Fail::Throw(error) => error,
                fail => return Err(fail),
            };
            return reject_now(self, error);
        }
        let done = match self.get_str(result, "done") {
            Ok(done) => self.to_boolean(done)?,
            Err(Fail::Throw(error)) => return reject_now(self, error),
            Err(fail) => return Err(fail),
        };
        let value = match self.get_str(result, "value") {
            Ok(value) => value,
            Err(Fail::Throw(error)) => return reject_now(self, error),
            Err(fail) => return Err(fail),
        };
        let intrinsic = Val::from_cell(self.promise_ctor);
        // An abrupt `PromiseResolve` on an unfinished result still closes the
        // sync iterator before rejecting (step 6).
        let wrapper = match self.promise_resolve_op(intrinsic, value) {
            Ok(wrapper) => wrapper,
            Err(Fail::Throw(error)) => {
                let error = if done || !close_on_rejection {
                    error
                } else {
                    self.afs_close_throw(iterator, error)?
                };
                return reject_now(self, error);
            }
            Err(fail) => return Err(fail),
        };
        let fulfill = self.native_promise_function(crate::native::N_AFS_FULFILL, 1, capability)?;
        if let Some(cell) = fulfill.cell {
            self.scope
                .mutate_cell(cell, |object, _| {
                    object.set_number(if done { 1.0 } else { 0.0 });
                })
                .map_err(fail_gc)?;
        }
        let value_reject =
            self.native_promise_function(crate::native::N_AFS_VALUE_REJECT, 1, capability)?;
        // `closeOnRejection` is captured by the rejection handler: an
        // unfinished result whose value promise rejects closes the sync
        // iterator with a throw completion before the rejection propagates
        // (steps 12–13).
        let close = !done && close_on_rejection;
        if let Some(cell) = value_reject.cell {
            self.scope
                .mutate_cell(cell, |object, token| {
                    object.set_primitive_id(u32::from(close));
                    if let Some(iter_cell) = iterator.cell {
                        object.set_home(token.field(iter_cell));
                    }
                })
                .map_err(fail_gc)?;
        }
        self.perform_promise_then(wrapper, fulfill, value_reject, capability)?;
        let _ = reject;
        Ok(promise)
    }

    pub(crate) fn afs_fulfill(
        &mut self,
        callee: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let done = callee
            .cell
            .map(|cell| self.scope.get(cell).map(|object| object.number() != 0.0))
            .transpose()
            .map_err(fail_gc)?
            .unwrap_or(false);
        self.iter_result(value, done)
    }

    pub(crate) fn afs_value_reject(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(Fail::Throw(reason));
        };
        let close = self.scope.get(function).map_err(fail_gc)?.primitive_id() != 0;
        let iterator = self
            .scope
            .read_field(function, |cell| cell.home())
            .map_err(fail_gc)?;
        let Some(iterator) = iterator.filter(|_| close) else {
            return Err(Fail::Throw(reason));
        };
        let reason = self.afs_close_throw(Val::from_cell(iterator), reason)?;
        Err(Fail::Throw(reason))
    }

    /// `Promise.reject ( r )` (ECMA-262 §27.2.4.6).
    pub(crate) fn promise_static_reject(
        &mut self,
        constructor: Val<'gc>,
        reason: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.reject is not a constructor"));
        }
        let capability = self.new_promise_capability(constructor)?;
        let (promise, _, reject) = self.capability_parts(capability)?;
        self.call_value(reject, Val::undef(), &[reason], CallMode::Call)?;
        Ok(promise)
    }

    /// `PerformPromiseThen` with a fresh caller-realm `%Promise%` capability.
    /// ShadowRealm.importValue returns this promise (proposal §3.1.4) rather
    /// than the receiver's species constructor result.
    pub(crate) fn shadow_capability_then(
        &mut self,
        promise: Val<'gc>,
        on_fulfilled: Val<'gc>,
        on_rejected: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let constructor = Val::from_cell(self.promise_ctor);
        let capability = self.new_promise_capability(constructor)?;
        let (result, _, _) = self.capability_parts(capability)?;
        self.perform_promise_then(promise, on_fulfilled, on_rejected, capability)?;
        Ok(result)
    }

    /// `Promise.prototype.then` (ECMA-262 §27.2.5.4). The result capability uses
    /// `SpeciesConstructor(promise, %Promise%)`, including the installed
    /// `%Symbol.species%` lookup on the receiver's constructor.
    pub(crate) fn promise_then(
        &mut self,
        promise: Val<'gc>,
        on_fulfilled: Val<'gc>,
        on_rejected: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.prototype.then is not a constructor"));
        }
        if !self.is_promise(promise)? {
            return Err(
                self.type_error("Promise.prototype.then called on an incompatible receiver")
            );
        }
        let ctor = self.species_constructor(promise)?;
        let capability = self.new_promise_capability(ctor)?;
        let (result, _, _) = self.capability_parts(capability)?;
        self.perform_promise_then(promise, on_fulfilled, on_rejected, capability)?;
        Ok(result)
    }

    /// `SpeciesConstructor(promise, %Promise%)` (ECMA-262 §7.3.22). The
    /// `"constructor"` property is read first, an `undefined` constructor falls
    /// back to the intrinsic, and a non-object constructor is a `TypeError`.
    /// An object constructor's installed `%Symbol.species%` property is then
    /// read; `undefined` or `null` selects the intrinsic, a constructor is used
    /// directly, and every other value is a `TypeError`.
    pub(crate) fn species_constructor(&mut self, promise: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        let ctor = self.get_str(promise, "constructor")?;
        if self.is_undefined(ctor) {
            return Ok(intrinsic);
        }
        if !self.is_object(ctor)? {
            return Err(self.type_error("Promise constructor property is not an object"));
        }
        let species = self.get(ctor, PKey::Sym(SYM_SPECIES), ctor)?;
        if self.is_nullish(species) {
            return Ok(intrinsic);
        }
        if self.promise_is_constructor(species)? {
            return Ok(species);
        }
        Err(self.type_error("Promise species is not a constructor"))
    }

    /// `Promise.prototype.catch` (ECMA-262 §27.2.5.1). This deliberately invokes
    /// the receiver's current `then` property rather than the intrinsic method.
    pub(crate) fn promise_catch(
        &mut self,
        promise: Val<'gc>,
        on_rejected: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.prototype.catch is not a constructor"));
        }
        let then = self.get_str(promise, "then")?;
        self.call_value(then, promise, &[Val::undef(), on_rejected], CallMode::Call)
    }

    /// Promise resolve functions (ECMA-262 §27.2.1.3.2). The shared
    /// `[[AlreadyResolved]]` flag is set before self-resolution, fulfillment, or
    /// thenable assimilation is attempted.
    pub(crate) fn promise_resolve_function(
        &mut self,
        callee: Val<'gc>,
        resolution: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise resolve function is not a constructor"));
        }
        let state = self.resolving_state(callee)?;
        if !self.mark_resolving(state)? {
            return Ok(Val::undef());
        }
        let promise = self.resolving_promise(state)?;
        self.resolve_promise(promise, resolution)?;
        Ok(Val::undef())
    }

    /// Promise reject functions (ECMA-262 §27.2.1.3.1).
    pub(crate) fn promise_reject_function(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise reject function is not a constructor"));
        }
        let state = self.resolving_state(callee)?;
        if !self.mark_resolving(state)? {
            return Ok(Val::undef());
        }
        let promise = self.resolving_promise(state)?;
        self.reject_promise(promise, reason)?;
        Ok(Val::undef())
    }

    /// The capturing executor inside `NewPromiseCapability` (ECMA-262 §27.2.1.5).
    pub(crate) fn promise_capability_executor(
        &mut self,
        callee: Val<'gc>,
        resolve: Val<'gc>,
        reject: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise capability executor is not a constructor"));
        }
        let Some(function) = callee.cell else {
            return Err(host("promise capability executor without a cell"));
        };
        let record = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise capability executor missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind() != KIND_PROMISE_CAPABILITY {
            return Err(host(
                "promise capability executor target is not a capability",
            ));
        }
        let (resolve_imm, resolve_raw, reject_imm, reject_raw) = {
            let cell = self.scope.get(record).map_err(fail_gc)?;
            (
                cell.capability_resolve_imm(),
                cell.capability_resolve_field().raw().raw(),
                cell.capability_reject_imm(),
                cell.capability_reject_field().raw().raw(),
            )
        };
        let existing_resolve = self.value_from_parts(resolve_imm, resolve_raw)?;
        let existing_reject = self.value_from_parts(reject_imm, reject_raw)?;
        if !self.is_undefined(existing_resolve) || !self.is_undefined(existing_reject) {
            return Err(self.type_error("Promise resolving functions were captured twice"));
        }
        self.scope
            .mutate_cell(record, |cell, token| {
                let extra = cell.extra_mut();
                write_slot(token, extra.capability_resolve_mut(), resolve);
                write_slot(token, extra.capability_reject_mut(), reject);
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// The promise brand check (ECMA-262 §27.2.1.6 `IsPromise`).
    pub(crate) fn is_promise(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.kind() == KIND_PROMISE)
    }

    /// Drain the realm promise-job queue in FIFO order. Jobs enqueueing more jobs
    /// are processed by the same checkpoint, as required for a microtask checkpoint.
    pub(super) fn drain_microtasks(&mut self) -> Result<(), Fail<'gc>> {
        while let Some(job) = self.microtasks.pop_front() {
            if let Err(fail) = self.run_microtask(job) {
                let cut = match &fail {
                    Fail::Host(_) => true,
                    Fail::Throw(value) => self.is_stack_overflow_value(*value),
                };
                if cut {
                    self.idb.cut = true;
                    let _ = self.idb_checkpoint();
                }
                return Err(fail);
            }
        }
        self.idb_checkpoint()
    }

    fn run_microtask(&mut self, job: Microtask<'gc>) -> Result<(), Fail<'gc>> {
        match job {
            Microtask::Reaction {
                handler,
                capability,
                rejection,
                argument,
            } => self.run_reaction_job(handler, capability, rejection, argument),
            Microtask::Thenable {
                promise,
                thenable,
                then,
            } => self.run_thenable_job(promise, thenable, then),
            Microtask::DynamicImport {
                promise,
                referrer,
                specifier,
                phase,
                kind,
            } => self.run_dynamic_import(promise, &referrer, &specifier, phase, kind),
            Microtask::Callback { callback } => self.run_queued_callback(callback),
            Microtask::MutationObservers => self.deliver_mutation_observers(),
            Microtask::LayoutObservers => self.deliver_layout_observers(),
        }
    }

    /// HTML §8.1.5.3 step 2: invoke the queued callback with no arguments.
    ///
    /// A thrown completion is reported, not propagated, so the remaining jobs
    /// of the checkpoint still run. The realm has no global `error` event
    /// handler in this tier, so the value is retained at `web.perf.lastError[0]`
    /// — the same convention `dom_record_listener_error` uses for listeners.
    fn run_queued_callback(&mut self, callback: Val<'gc>) -> Result<(), Fail<'gc>> {
        match self.call_value(callback, Val::undef(), &[], CallMode::Call) {
            Ok(_) => Ok(()),
            Err(Fail::Throw(value)) => self.perf_record_microtask_error(value),
            Err(fail) => Err(fail),
        }
    }

    /// The job closure created by `NewPromiseReactionJob` (ECMA-262 §27.2.2.1).
    /// Handler exceptions become rejections of the derived promise; missing
    /// handlers pass fulfillment through or propagate rejection as a throw completion.
    fn run_reaction_job(
        &mut self,
        handler: Val<'gc>,
        capability: Gc<'gc, JsCell>,
        rejection: bool,
        argument: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let handler = vm.root_native(handler);
            let capability_root = vm.root_native(Val::from_cell(capability));
            let argument = vm.root_native(argument);
            let handler_value = handler.get(vm);
            let argument_value = argument.get(vm);
            let (failed, outcome) = if vm.is_undefined(handler_value) {
                (rejection, argument_value)
            } else {
                match vm.call_value(
                    handler_value,
                    Val::undef(),
                    &[argument_value],
                    CallMode::Call,
                ) {
                    Ok(value) => (false, value),
                    Err(Fail::Throw(reason)) => (true, reason),
                    Err(fail @ Fail::Host(_)) => return Err(fail),
                }
            };
            // The job was popped before its callback ran. Keep the spec record
            // and completion rooted across the script callback: unlike bytecode
            // frame registers, Rust locals are invisible to a moving safepoint.
            let outcome = vm.root_native(outcome);
            let capability_value = capability_root.get(vm);
            let capability = capability_value
                .cell
                .ok_or_else(|| host("promise reaction lost its capability"))?;
            let (_, resolve, reject) = vm.capability_parts(capability)?;
            let resolve = vm.root_native(resolve);
            let reject = vm.root_native(reject);
            let outcome = outcome.get(vm);
            if failed {
                let reject = reject.get(vm);
                vm.call_value(reject, Val::undef(), &[outcome], CallMode::Call)?;
            } else {
                let resolve = resolve.get(vm);
                vm.call_value(resolve, Val::undef(), &[outcome], CallMode::Call)?;
            }
            Ok(())
        })
    }

    /// The job closure created by `NewPromiseResolveThenableJob`
    /// (ECMA-262 §27.2.2.2). The job is data in the FIFO queue, so cyclic
    /// thenables cannot recurse through Rust native frames.
    fn run_thenable_job(
        &mut self,
        promise: Gc<'gc, JsCell>,
        thenable: Val<'gc>,
        then: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let promise = vm.root_native(Val::from_cell(promise));
            let thenable = vm.root_native(thenable);
            let then = vm.root_native(then);
            let resolving = vm.create_resolving_functions(promise.get(vm))?;
            let resolve = vm.root_native(resolving.resolve);
            let reject = vm.root_native(resolving.reject);
            let completion = vm.call_value(
                then.get(vm),
                thenable.get(vm),
                &[resolve.get(vm), reject.get(vm)],
                CallMode::Call,
            );
            match completion {
                Ok(_) => Ok(()),
                Err(Fail::Throw(reason)) => {
                    let reason = vm.root_native(reason);
                    vm.call_value(
                        reject.get(vm),
                        Val::undef(),
                        &[reason.get(vm)],
                        CallMode::Call,
                    )?;
                    Ok(())
                }
                Err(fail @ Fail::Host(_)) => Err(fail),
            }
        })
    }

    fn new_promise_object(&mut self, new_target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // `OrdinaryCreateFromConstructor` for the promise internal slots
        // (ECMA-262 §27.2.3.1 step 3).
        let proto_value = self.get_str(new_target, "prototype")?;
        let proto = if self.is_object(proto_value)? {
            proto_value.cell.unwrap_or(self.promise_proto)
        } else if let Some(realm_proto) = self.ctor_realm_proto_named(new_target, "Promise")? {
            realm_proto
        } else {
            self.promise_proto
        };
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(PROMISE_PENDING);
                cell
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    /// `CreateResolvingFunctions` (ECMA-262 §27.2.1.3).
    fn create_resolving_functions(
        &mut self,
        promise: Val<'gc>,
    ) -> Result<ResolvingFunctions<'gc>, Fail<'gc>> {
        let Some(promise_cell) = promise.cell else {
            return Err(host("promise resolving functions for a non-object"));
        };
        let state = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE_RESOLVING);
                cell.set_target(token.field(promise_cell));
                cell.set_iter_done(false);
                cell
            })
            .map_err(fail_gc)?;
        let resolve = self.native_promise_function(N_PROMISE_RESOLVE_FUNCTION, 1, state)?;
        let reject = self.native_promise_function(N_PROMISE_REJECT_FUNCTION, 1, state)?;
        Ok(ResolvingFunctions { resolve, reject })
    }

    /// `NewPromiseCapability` (ECMA-262 §27.2.1.5). The internal cell is the
    /// spec record; it is not exposed as a language object.
    fn new_promise_capability(
        &mut self,
        constructor: Val<'gc>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        if !self.promise_is_constructor(constructor)? {
            return Err(self.type_error("Promise capability receiver is not a constructor"));
        }
        self.with_native_roots(|vm| {
            let constructor = vm.root_native(constructor);
            let record = vm
                .scope
                .alloc_with(|_| JsCell::blank(KIND_PROMISE_CAPABILITY))
                .map_err(fail_gc)?;
            let record_root = vm.root_native(Val::from_cell(record));
            let executor = vm.native_promise_function(N_PROMISE_CAPABILITY_EXECUTOR, 2, record)?;
            let executor = vm.root_native(executor);
            let promise = vm.construct(constructor.get(vm), vec![executor.get(vm)])?;
            let promise = vm.root_native(promise);
            let record_value = record_root.get(vm);
            let record = record_value
                .cell
                .ok_or_else(|| host("promise capability record missing"))?;
            let Some(promise_cell) = promise.get(vm).cell else {
                return Err(host("Promise constructor did not produce an object"));
            };
            vm.scope
                .mutate_cell(record, |cell, token| {
                    cell.set_target(token.field(promise_cell));
                })
                .map_err(fail_gc)?;
            let (_, resolve, reject) = vm.capability_parts(record)?;
            if !vm.is_callable(resolve)? || !vm.is_callable(reject)? {
                return Err(vm.type_error(
                    "Promise constructor did not provide callable resolving functions",
                ));
            }
            Ok(record)
        })
    }

    fn promise_is_constructor(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.kind() == KIND_FUNCTION && object.constructable())
    }

    fn capability_parts(
        &mut self,
        capability: Gc<'gc, JsCell>,
    ) -> Result<(Val<'gc>, Val<'gc>, Val<'gc>), Fail<'gc>> {
        let promise = self
            .scope
            .read_field(capability, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise capability missing its promise"))?;
        let (resolve_imm, resolve_raw, reject_imm, reject_raw) = {
            let cell = self.scope.get(capability).map_err(fail_gc)?;
            (
                cell.capability_resolve_imm(),
                cell.capability_resolve_field().raw().raw(),
                cell.capability_reject_imm(),
                cell.capability_reject_field().raw().raw(),
            )
        };
        let resolve = self.value_from_parts(resolve_imm, resolve_raw)?;
        let reject = self.value_from_parts(reject_imm, reject_raw)?;
        Ok((Val::from_cell(promise), resolve, reject))
    }

    fn perform_promise_then(
        &mut self,
        promise: Val<'gc>,
        on_fulfilled: Val<'gc>,
        on_rejected: Val<'gc>,
        capability: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        // `PerformPromiseThen` (ECMA-262 §27.2.5.4.1). Non-callable handlers are
        // the spec's empty JobCallbacks and are represented by `undefined`.
        let fulfill_handler = if self.is_callable(on_fulfilled)? {
            on_fulfilled
        } else {
            Val::undef()
        };
        let reject_handler = if self.is_callable(on_rejected)? {
            on_rejected
        } else {
            Val::undef()
        };
        let Some(promise_cell) = promise.cell else {
            return Err(host("promise reaction without a promise cell"));
        };
        let (state, result_imm, result_raw) = {
            let cell = self.scope.get(promise_cell).map_err(fail_gc)?;
            (
                cell.primitive_id(),
                cell.promise_result_imm(),
                cell.promise_result_field().raw().raw(),
            )
        };
        if state == PROMISE_PENDING {
            self.scope
                .mutate_cell(promise_cell, |cell, token| {
                    let mut fulfill = PromiseReaction {
                        handler: Slot::undef(),
                        capability: token.field(capability),
                    };
                    write_slot(token, &mut fulfill.handler, fulfill_handler);
                    let extra = cell.extra_mut();
                    extra.promise_fulfill_reactions_mut().push(fulfill);
                    let mut reject = PromiseReaction {
                        handler: Slot::undef(),
                        capability: token.field(capability),
                    };
                    write_slot(token, &mut reject.handler, reject_handler);
                    extra.promise_reject_reactions_mut().push(reject);
                })
                .map_err(fail_gc)?;
            return Ok(());
        }
        let rejection = state == PROMISE_REJECTED;
        if state != PROMISE_FULFILLED && !rejection {
            return Err(host("promise has an invalid state"));
        }
        let argument = self.value_from_parts(result_imm, result_raw)?;
        self.microtasks.push_back(Microtask::Reaction {
            handler: if rejection {
                reject_handler
            } else {
                fulfill_handler
            },
            capability,
            rejection,
            argument,
        });
        Ok(())
    }

    /// Steps 7–15 of promise resolve functions (ECMA-262 §27.2.1.3.2), after
    /// `[[AlreadyResolved]]` has been claimed.
    pub(crate) fn resolve_promise(
        &mut self,
        promise: Gc<'gc, JsCell>,
        resolution: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let promise = vm.root_native(Val::from_cell(promise));
            let fresh_promise = |vm: &Interp<'gc>| {
                promise
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("promise resolution lost its promise"))
            };
            let resolution = vm.root_native(resolution);
            if resolution
                .get(vm)
                .same_object(Val::from_cell(fresh_promise(vm)?))
            {
                let error = vm.make_error(
                    vm.type_error_proto,
                    "TypeError",
                    "A promise cannot resolve to itself",
                )?;
                return vm.reject_promise(fresh_promise(vm)?, error);
            }
            if !vm.is_object(resolution.get(vm))? {
                return vm.fulfill_promise(fresh_promise(vm)?, resolution.get(vm));
            }
            let then = match vm.get_str(resolution.get(vm), "then") {
                Ok(value) => value,
                Err(Fail::Throw(reason)) => {
                    return vm.reject_promise(fresh_promise(vm)?, reason);
                }
                Err(fail @ Fail::Host(_)) => return Err(fail),
            };
            if !vm.is_callable(then)? {
                return vm.fulfill_promise(fresh_promise(vm)?, resolution.get(vm));
            }
            vm.microtasks.push_back(Microtask::Thenable {
                promise: fresh_promise(vm)?,
                thenable: resolution.get(vm),
                then,
            });
            Ok(())
        })
    }

    /// `FulfillPromise` (ECMA-262 §27.2.1.4).
    fn fulfill_promise(
        &mut self,
        promise: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.settle_promise(promise, value, false)
    }

    /// `RejectPromise` (ECMA-262 §27.2.1.7). `HostPromiseRejectionTracker` is the
    /// default no-op host hook, so `[[PromiseIsHandled]]` has no observable effect here.
    pub(crate) fn reject_promise(
        &mut self,
        promise: Gc<'gc, JsCell>,
        reason: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.settle_promise(promise, reason, true)
    }

    fn settle_promise(
        &mut self,
        promise: Gc<'gc, JsCell>,
        result: Val<'gc>,
        rejection: bool,
    ) -> Result<(), Fail<'gc>> {
        let reactions = {
            let cell = self.scope.get(promise).map_err(fail_gc)?;
            if cell.kind() != KIND_PROMISE {
                return Err(host("settling a non-promise object"));
            }
            if cell.primitive_id() != PROMISE_PENDING {
                return Ok(());
            }
            let source: &[PromiseReaction] = cell.extra().map_or(&[], |extra| {
                if rejection {
                    extra.promise_reject_reactions()
                } else {
                    extra.promise_fulfill_reactions()
                }
            });
            source
                .iter()
                .map(|reaction| ReactionSnap {
                    handler_imm: reaction.handler.imm,
                    handler_raw: reaction.handler.edge.raw().raw(),
                    capability_raw: reaction.capability.raw().raw(),
                })
                .collect::<Vec<_>>()
        };
        let changed = self
            .scope
            .mutate_cell(promise, |cell, token| {
                if cell.primitive_id() != PROMISE_PENDING {
                    return false;
                }
                let extra = cell.extra_mut();
                write_slot(token, extra.promise_result_mut(), result);
                extra.promise_fulfill_reactions_mut().clear();
                extra.promise_reject_reactions_mut().clear();
                cell.set_primitive_id(if rejection {
                    PROMISE_REJECTED
                } else {
                    PROMISE_FULFILLED
                });
                true
            })
            .map_err(fail_gc)?;
        if !changed {
            return Ok(());
        }
        // `TriggerPromiseReactions` (ECMA-262 §27.2.1.8), preserving list order.
        for reaction in reactions {
            let handler = self.value_from_parts(reaction.handler_imm, reaction.handler_raw)?;
            let capability = self.cell_from_raw(reaction.capability_raw)?;
            self.microtasks.push_back(Microtask::Reaction {
                handler,
                capability,
                rejection,
                argument: result,
            });
        }
        Ok(())
    }

    fn native_promise_function(
        &mut self,
        native_id: u32,
        length: u32,
        target: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.function_proto;
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_FUNCTION);
                cell.set_proto(token.field(proto));
                cell.set_native_id(native_id);
                cell.set_length(f64::from(length));
                cell.set_target(token.field(target));
                cell
            })
            .map_err(fail_gc)?;
        self.def_val(
            cell,
            &PKey::Str("length".into()),
            Val::number(f64::from(length)),
            false,
            false,
            true,
        )?;
        let empty = self.new_string("")?;
        self.def_val(cell, &PKey::Str("name".into()), empty, false, false, true)?;
        Ok(Val::from_cell(cell))
    }

    fn resolving_state(&mut self, callee: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("promise resolving function without a cell"));
        };
        let state = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise resolving function missing its state"))?;
        if self.scope.get(state).map_err(fail_gc)?.kind() != KIND_PROMISE_RESOLVING {
            return Err(host("promise resolving function target is not its state"));
        }
        Ok(state)
    }

    fn mark_resolving(&mut self, state: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        if self.scope.get(state).map_err(fail_gc)?.iter_done() {
            return Ok(false);
        }
        self.scope
            .mutate_cell(state, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        Ok(true)
    }

    fn resolving_promise(&mut self, state: Gc<'gc, JsCell>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let promise = self
            .scope
            .read_field(state, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise resolving state missing its promise"))?;
        if self.scope.get(promise).map_err(fail_gc)?.kind() != KIND_PROMISE {
            return Err(host("promise resolving state target is not a promise"));
        }
        Ok(promise)
    }

    /// `Promise.withResolvers ( )` (ECMA-262 §27.2.4.9). The object properties
    /// are data properties written in `promise`, `resolve`, `reject` order.
    pub(crate) fn promise_with_resolvers(
        &mut self,
        constructor: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.withResolvers is not a constructor"));
        }
        let capability = self.new_promise_capability(constructor)?;
        let (promise, resolve, reject) = self.capability_parts(capability)?;
        let obj = self.new_object()?;
        self.create_data_str(obj, "promise", promise)?;
        self.create_data_str(obj, "resolve", resolve)?;
        self.create_data_str(obj, "reject", reject)?;
        Ok(obj)
    }

    /// `Promise.try ( callback, ...args )` (ECMA-262 §27.2.4.8). A throwing or
    /// non-callable callback rejects the result promise instead of throwing
    /// synchronously; a returning callback has its result adopted through
    /// `PromiseResolve`, so a returned thenable is unwrapped.
    pub(crate) fn promise_try(
        &mut self,
        constructor: Val<'gc>,
        args: &[Val<'gc>],
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.try is not a constructor"));
        }
        if !self.is_object(constructor)? {
            return Err(self.type_error("Promise.try called on a non-object receiver"));
        }
        let callback = args.first().copied().unwrap_or_else(Val::undef);
        let rest: Vec<Val<'gc>> = if args.len() > 1 {
            args[1..].to_vec()
        } else {
            Vec::new()
        };
        match self.call_value(callback, Val::undef(), &rest, CallMode::Call) {
            Ok(value) => self.promise_resolve_op(constructor, value),
            Err(Fail::Throw(reason)) => {
                let capability = self.new_promise_capability(constructor)?;
                let (promise, _, reject) = self.capability_parts(capability)?;
                self.call_value(reject, Val::undef(), &[reason], CallMode::Call)?;
                Ok(promise)
            }
            Err(fail @ Fail::Host(_)) => Err(fail),
        }
    }

    /// `Promise.prototype.finally ( onFinally )` (ECMA-262 §27.2.5.3). The
    /// receiver check is `IsObject`, not `IsPromise`: the method deliberately
    /// delegates to the receiver's own `then` property, so thenable-shaped
    /// objects participate. A non-callable `onFinally` is passed through
    /// unchanged on both reactions.
    pub(crate) fn promise_finally(
        &mut self,
        promise: Val<'gc>,
        on_finally: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise.prototype.finally is not a constructor"));
        }
        if !self.is_object(promise)? {
            return Err(
                self.type_error("Promise.prototype.finally called on a non-object receiver")
            );
        }
        let ctor = self.species_constructor(promise)?;
        let (then_finally, catch_finally) = if self.is_callable(on_finally)? {
            (
                self.make_finally_closure(on_finally, ctor, true)?,
                self.make_finally_closure(on_finally, ctor, false)?,
            )
        } else {
            (on_finally, on_finally)
        };
        let then = self.get_str(promise, "then")?;
        if !self.is_callable(then)? {
            return Err(self.type_error("Promise.prototype.finally: then is not callable"));
        }
        self.call_value(
            then,
            promise,
            &[then_finally, catch_finally],
            CallMode::Call,
        )
    }

    /// The `thenFinally` / `catchFinally` closures of `finally` (ECMA-262
    /// §27.2.5.3). Each runs `onFinally`, resolves the species constructor on
    /// the result, and chains the original value or reason through a zero-length
    /// thunk or thrower so the settlement passes through unchanged.
    pub(crate) fn promise_finally_closure(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        fulfill: bool,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A finally closure is not a constructor"));
        }
        let record = self.element_record(callee)?;
        let on_finally = self.read_extra_slot_field(record, |extra| extra.promise_result())?;
        let ctor = self.read_extra_slot_field(record, |extra| extra.capability_resolve())?;
        let result = self.call_value(on_finally, Val::undef(), &[], CallMode::Call)?;
        let p = self.promise_resolve_op(ctor, result)?;
        let thunk = self.make_finally_thunk(argument, fulfill)?;
        let then = self.get_str(p, "then")?;
        if !self.is_callable(then)? {
            return Err(self.type_error("finally chained then is not callable"));
        }
        self.call_value(then, p, &[thunk], CallMode::Call)
    }

    /// The `valueThunk` closure of `finally` (ECMA-262 §27.2.5.3): return the
    /// captured fulfillment value unchanged.
    pub(crate) fn promise_value_thunk(
        &mut self,
        callee: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A finally value thunk is not a constructor"));
        }
        let record = self.element_record(callee)?;
        self.read_extra_slot_field(record, |extra| extra.promise_result())
    }

    /// The `thrower` closure of `finally` (ECMA-262 §27.2.5.3): throw the
    /// captured rejection reason unchanged.
    pub(crate) fn promise_reason_thrower(
        &mut self,
        callee: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A finally thrower is not a constructor"));
        }
        let record = self.element_record(callee)?;
        let reason = self.read_extra_slot_field(record, |extra| extra.promise_result())?;
        Err(Fail::Throw(reason))
    }

    /// `Promise.all / allSettled / any / race ( iterable )` (ECMA-262
    /// §27.2.4.1, §27.2.4.2, §27.2.4.3, §27.2.4.5). One shell implements all four
    /// because their outer steps are identical: capability first, then
    /// `GetPromiseResolve` and `GetIterator` guarded by `IfAbruptRejectPromise`,
    /// then the perform loop, with `IteratorClose` applied to an abrupt result
    /// exactly when the iterator record's `[[Done]]` is still false.
    pub(crate) fn promise_combinator(
        &mut self,
        constructor: Val<'gc>,
        iterable: Val<'gc>,
        kind: CombinatorKind,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise combinator statics are not constructors"));
        }
        let capability = self.new_promise_capability(constructor)?;
        let promise_resolve = match self.get_promise_resolve(constructor) {
            Ok(resolve) => resolve,
            Err(Fail::Throw(reason)) => {
                return self.reject_capability_with(capability, reason);
            }
            Err(fail @ Fail::Host(_)) => return Err(fail),
        };
        let mut record = match self.get_iterator_record(iterable) {
            Ok(record) => record,
            Err(Fail::Throw(reason)) => {
                return self.reject_capability_with(capability, reason);
            }
            Err(fail @ Fail::Host(_)) => return Err(fail),
        };
        let result = match kind {
            CombinatorKind::All => {
                self.perform_promise_all(capability, constructor, promise_resolve, &mut record)
            }
            CombinatorKind::AllSettled => self.perform_promise_all_settled(
                capability,
                constructor,
                promise_resolve,
                &mut record,
            ),
            CombinatorKind::Any => {
                self.perform_promise_any(capability, constructor, promise_resolve, &mut record)
            }
            CombinatorKind::Race => {
                self.perform_promise_race(capability, constructor, promise_resolve, &mut record)
            }
        };
        match result {
            Ok(promise) => Ok(promise),
            Err(Fail::Throw(reason)) => {
                if !record.done {
                    self.iterator_close_preserving_throw(&record);
                }
                self.reject_capability_with(capability, reason)
            }
            Err(fail @ Fail::Host(_)) => Err(fail),
        }
    }

    /// `Promise.allKeyed` / `Promise.allSettledKeyed` entry — the keyed
    /// combinators mirror the iterable ones except the input is an object
    /// whose own enumerable properties supply the elements. A non-object
    /// argument rejects through the capability rather than throwing
    /// synchronously.
    pub(crate) fn promise_combinator_keyed(
        &mut self,
        constructor: Val<'gc>,
        promises: Val<'gc>,
        kind: CombinatorKind,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("Promise combinator statics are not constructors"));
        }
        let capability = self.new_promise_capability(constructor)?;
        let promise_resolve = match self.get_promise_resolve(constructor) {
            Ok(resolve) => resolve,
            Err(Fail::Throw(reason)) => {
                return self.reject_capability_with(capability, reason);
            }
            Err(fail @ Fail::Host(_)) => return Err(fail),
        };
        if !self.is_object(promises)? {
            let proto = self.type_error_proto;
            let error = self.make_error(
                proto,
                "TypeError",
                "Promise combinator argument is not an object",
            )?;
            return self.reject_capability_with(capability, error);
        }
        let result =
            self.perform_promise_keyed(capability, constructor, promise_resolve, promises, kind);
        match result {
            Ok(promise) => Ok(promise),
            Err(Fail::Throw(reason)) => self.reject_capability_with(capability, reason),
            Err(fail @ Fail::Host(_)) => Err(fail),
        }
    }
    /// `PerformPromiseAllKeyed` — the own-key snapshot comes first, then each
    /// key is filtered through `[[GetOwnProperty]]` for enumerability before
    /// its value read. Elements write into the shared values array at their
    /// key-order index exactly like the iterable combinators; the keyed shape
    /// only appears when the count reaches zero and the null-prototype result
    /// object is built from the parallel keys and values lists. The state
    /// cell carries the keys array in `home` and marks the keyed shape in
    /// `strict`.
    fn perform_promise_keyed(
        &mut self,
        capability: Gc<'gc, JsCell>,
        constructor: Val<'gc>,
        promise_resolve: Val<'gc>,
        promises: Val<'gc>,
        kind: CombinatorKind,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.new_combinator_state(capability)?;
        let keys_array = self.new_array()?;
        let keys_cell = keys_array
            .cell
            .ok_or_else(|| host("keyed combinator keys array without a cell"))?;
        self.scope
            .mutate_cell(state, |cell, token| {
                cell.set_strict(true);
                cell.set_home(token.field(keys_cell));
            })
            .map_err(fail_gc)?;
        let own_keys = self.own_property_keys(promises)?;
        let mut index = 0.0_f64;
        for key in &own_keys {
            let Some(desc) = self.own_property(promises, key)? else {
                continue;
            };
            if !desc.enumerable {
                continue;
            }
            let key_value = self.key_value(key)?;
            self.create_data_push(keys_array, key_value)?;
            let value = self.get(promises, key.clone(), promises)?;
            let values = self.combinator_values(state)?;
            self.create_data_push(values, Val::undef())?;
            let next_promise =
                self.call_value(promise_resolve, constructor, &[value], CallMode::Call)?;
            let on_fulfilled = match kind {
                CombinatorKind::All => {
                    self.make_element_function(state, index, N_PROMISE_ALL_ELEMENT)?
                }
                CombinatorKind::AllSettled => {
                    self.make_element_function(state, index, N_PROMISE_SETTLED_FULFILL_ELEMENT)?
                }
                _ => return Err(host("unsupported keyed combinator kind")),
            };
            let on_rejected = match kind {
                CombinatorKind::All => {
                    let (_, _, reject) = self.capability_parts(capability)?;
                    reject
                }
                CombinatorKind::AllSettled => self.make_element_function_sharing(
                    state,
                    index,
                    N_PROMISE_SETTLED_REJECT_ELEMENT,
                    on_fulfilled,
                )?,
                _ => return Err(host("unsupported keyed combinator kind")),
            };
            index += 1.0;
            self.bump_combinator_count(state, 1.0)?;
            self.invoke_method(next_promise, "then", &[on_fulfilled, on_rejected])?;
        }
        self.count_down_and_maybe_resolve(state)?;
        let (promise, _, _) = self.capability_parts(capability)?;
        Ok(promise)
    }
    /// `GetPromiseResolve` (ECMA-262 §27.2.4.1.1).
    fn get_promise_resolve(&mut self, constructor: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let resolve = self.get_str(constructor, "resolve")?;
        if !self.is_callable(resolve)? {
            return Err(self.type_error("Promise resolve is not callable"));
        }
        Ok(resolve)
    }

    /// The abrupt branch of `IfAbruptRejectPromise` (ECMA-262 §27.2.1.1.1):
    /// the capability reject function is called with the completion value and
    /// the capability promise is returned. A throwing reject call propagates
    /// synchronously, exactly as the spec's `? Call` prefix requires.
    fn reject_capability_with(
        &mut self,
        capability: Gc<'gc, JsCell>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (promise, _, reject) = self.capability_parts(capability)?;
        self.call_value(reject, Val::undef(), &[reason], CallMode::Call)?;
        Ok(promise)
    }

    /// `PerformPromiseAll` (ECMA-262 §27.2.4.1.2). The values list is a real
    /// array under construction: it is unreachable from script until the count
    /// reaches zero, where it is passed to the resolve function exactly as
    /// `CreateArrayFromList` would produce it.
    fn perform_promise_all(
        &mut self,
        capability: Gc<'gc, JsCell>,
        constructor: Val<'gc>,
        promise_resolve: Val<'gc>,
        record: &mut IterRecord<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.new_combinator_state(capability)?;
        let mut index = 0.0_f64;
        loop {
            let Some(next) = self.iterator_step_value(record)? else {
                self.count_down_and_maybe_resolve(state)?;
                let (promise, _, _) = self.capability_parts(capability)?;
                return Ok(promise);
            };
            let values = self.combinator_values(state)?;
            if index >= 4_294_967_295.0 {
                return Err(self.range_error("Promise combinator index exceeds array range"));
            }
            self.create_data_push(values, Val::undef())?;
            let next_promise =
                self.call_value(promise_resolve, constructor, &[next], CallMode::Call)?;
            let on_fulfilled = self.make_element_function(state, index, N_PROMISE_ALL_ELEMENT)?;
            index += 1.0;
            self.bump_combinator_count(state, 1.0)?;
            let (_, _, reject) = self.capability_parts(capability)?;
            self.invoke_method(next_promise, "then", &[on_fulfilled, reject])?;
        }
    }

    /// `PerformPromiseAllSettled` (ECMA-262 §27.2.4.2.1). The fulfill and
    /// reject callbacks of one element share one `[[AlreadyCalled]]` record, so
    /// both native functions point at the same per-element state cell.
    fn perform_promise_all_settled(
        &mut self,
        capability: Gc<'gc, JsCell>,
        constructor: Val<'gc>,
        promise_resolve: Val<'gc>,
        record: &mut IterRecord<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.new_combinator_state(capability)?;
        let mut index = 0.0_f64;
        loop {
            let Some(next) = self.iterator_step_value(record)? else {
                self.count_down_and_maybe_resolve(state)?;
                let (promise, _, _) = self.capability_parts(capability)?;
                return Ok(promise);
            };
            let values = self.combinator_values(state)?;
            if index >= 4_294_967_295.0 {
                return Err(self.range_error("Promise combinator index exceeds array range"));
            }
            self.create_data_push(values, Val::undef())?;
            let next_promise =
                self.call_value(promise_resolve, constructor, &[next], CallMode::Call)?;
            let on_fulfilled =
                self.make_element_function(state, index, N_PROMISE_SETTLED_FULFILL_ELEMENT)?;
            let on_rejected = self.make_element_function_sharing(
                state,
                index,
                N_PROMISE_SETTLED_REJECT_ELEMENT,
                on_fulfilled,
            )?;
            index += 1.0;
            self.bump_combinator_count(state, 1.0)?;
            self.invoke_method(next_promise, "then", &[on_fulfilled, on_rejected])?;
        }
    }

    /// `PerformPromiseAny` (ECMA-262 §27.2.4.3.1).
    fn perform_promise_any(
        &mut self,
        capability: Gc<'gc, JsCell>,
        constructor: Val<'gc>,
        promise_resolve: Val<'gc>,
        record: &mut IterRecord<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.new_combinator_state(capability)?;
        let mut index = 0.0_f64;
        loop {
            let Some(next) = self.iterator_step_value(record)? else {
                self.count_down_and_maybe_reject_any(state)?;
                let (promise, _, _) = self.capability_parts(capability)?;
                return Ok(promise);
            };
            let errors = self.combinator_values(state)?;
            if index >= 4_294_967_295.0 {
                return Err(self.range_error("Promise combinator index exceeds array range"));
            }
            self.create_data_push(errors, Val::undef())?;
            let next_promise =
                self.call_value(promise_resolve, constructor, &[next], CallMode::Call)?;
            let on_rejected = self.make_element_function(state, index, N_PROMISE_ANY_ELEMENT)?;
            index += 1.0;
            self.bump_combinator_count(state, 1.0)?;
            let (_, resolve, _) = self.capability_parts(capability)?;
            self.invoke_method(next_promise, "then", &[resolve, on_rejected])?;
        }
    }

    /// `PerformPromiseRace` (ECMA-262 §27.2.4.5.1). There is no count and no
    /// element state: the capability resolving functions are wired directly.
    fn perform_promise_race(
        &mut self,
        capability: Gc<'gc, JsCell>,
        constructor: Val<'gc>,
        promise_resolve: Val<'gc>,
        record: &mut IterRecord<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        loop {
            let Some(next) = self.iterator_step_value(record)? else {
                let (promise, _, _) = self.capability_parts(capability)?;
                return Ok(promise);
            };
            let next_promise =
                self.call_value(promise_resolve, constructor, &[next], CallMode::Call)?;
            let (_, resolve, reject) = self.capability_parts(capability)?;
            self.invoke_method(next_promise, "then", &[resolve, reject])?;
        }
    }

    /// The `Promise.all` resolve element function (ECMA-262 §27.2.4.1.2).
    pub(crate) fn promise_all_element(
        &mut self,
        callee: Val<'gc>,
        value: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise element function is not a constructor"));
        }
        let Some((state, index)) = self.claim_element(callee)? else {
            return Ok(Val::undef());
        };
        let values = self.combinator_values(state)?;
        self.create_data_index(values, index, value)?;
        self.count_down_and_maybe_resolve(state)?;
        Ok(Val::undef())
    }

    /// The `Promise.allSettled` element functions (ECMA-262 §27.2.4.2.1). The
    /// snapshot object is created before the index write, with `status` defined
    /// before `value` or `reason` exactly as the spec orders them.
    pub(crate) fn promise_settled_element(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        fulfill: bool,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise element function is not a constructor"));
        }
        let Some((state, index)) = self.claim_element(callee)? else {
            return Ok(Val::undef());
        };
        let obj = self.new_object()?;
        let status = if fulfill { "fulfilled" } else { "rejected" };
        let status_val = self.new_string(status)?;
        self.create_data_str(obj, "status", status_val)?;
        let key = if fulfill { "value" } else { "reason" };
        self.create_data_str(obj, key, argument)?;
        let values = self.combinator_values(state)?;
        self.create_data_index(values, index, obj)?;
        self.count_down_and_maybe_resolve(state)?;
        Ok(Val::undef())
    }

    /// The `Promise.any` reject element function (ECMA-262 §27.2.4.3.1).
    pub(crate) fn promise_any_element(
        &mut self,
        callee: Val<'gc>,
        error: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("A promise element function is not a constructor"));
        }
        let Some((state, index)) = self.claim_element(callee)? else {
            return Ok(Val::undef());
        };
        let errors = self.combinator_values(state)?;
        self.create_data_index(errors, index, error)?;
        self.count_down_and_maybe_reject_any(state)?;
        Ok(Val::undef())
    }

    /// Steps shared by every element function: read the per-element record,
    /// check and set the spec `[[AlreadyCalled]]` flag, and return the shared
    /// combinator state plus the element index. `None` means the callback was
    /// already invoked and must return `undefined` without further effect.
    fn claim_element(
        &mut self,
        callee: Val<'gc>,
    ) -> Result<Option<(Gc<'gc, JsCell>, u32)>, Fail<'gc>> {
        let record = self.element_record(callee)?;
        if self.scope.get(record).map_err(fail_gc)?.iter_done() {
            return Ok(None);
        }
        self.scope
            .mutate_cell(record, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        let index = self.scope.get(record).map_err(fail_gc)?.number();
        let state = self
            .scope
            .read_field(record, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise element record missing its combinator state"))?;
        if self.scope.get(state).map_err(fail_gc)?.kind() != KIND_PROMISE_COMBINATOR {
            return Err(host(
                "promise element record target is not combinator state",
            ));
        }
        let index = u32::try_from(index as u64).unwrap_or(u32::MAX);
        Ok(Some((state, index)))
    }

    /// Decrement the shared count and, when it reaches zero, resolve the result
    /// capability with the values array (`all` and `allSettled` paths).
    fn count_down_and_maybe_resolve(&mut self, state: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        if !self.count_down(state)? {
            return Ok(());
        }
        let values = self.combinator_values(state)?;
        // `CreateKeyedPromiseCombinatorResultObject`: keyed combinators resolve
        // with a null-prototype object whose properties appear in key order —
        // settlement order never disturbs it.
        let keyed = self.scope.get(state).map_err(fail_gc)?.strict();
        let resolved = if keyed {
            let keys = self
                .scope
                .read_field(state, |cell| cell.home())
                .map_err(fail_gc)?
                .ok_or_else(|| host("keyed combinator state missing its keys array"))?;
            let keys = Val::from_cell(keys);
            let len = value::to_uint32(self.length_of(keys)?.max(0.0));
            let out_cell = self
                .scope
                .alloc_with(|_token| JsCell::blank(KIND_ORDINARY))
                .map_err(fail_gc)?;
            let out = Val::from_cell(out_cell);
            let mut index = 0u32;
            while index < len {
                let key = self.get_index(keys, index)?;
                let value = self.get_index(values, index)?;
                let pkey = self.val_key(key)?;
                self.create_data_property_or_throw(out, &pkey, value)?;
                index = index.saturating_add(1);
            }
            out
        } else {
            values
        };
        let capability = self.combinator_capability(state)?;
        let (_, resolve, _) = self.capability_parts(capability)?;
        self.call_value(resolve, Val::undef(), &[resolved], CallMode::Call)?;
        Ok(())
    }

    /// Decrement the shared count and, when it reaches zero, reject the result
    /// capability with a newly created `AggregateError` object whose
    /// non-enumerable `errors` own property is the reasons array
    /// (ECMA-262 §27.2.4.3.1).
    fn count_down_and_maybe_reject_any(&mut self, state: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        if !self.count_down(state)? {
            return Ok(());
        }
        let errors = self.combinator_values(state)?;
        let capability = self.combinator_capability(state)?;
        let aggregate = self.new_aggregate_error(errors)?;
        let (_, _, reject) = self.capability_parts(capability)?;
        self.call_value(reject, Val::undef(), &[aggregate], CallMode::Call)?;
        Ok(())
    }

    /// Shared `remainingElementsCount` record arithmetic. Returns true when the
    /// count reached zero, the exact condition the spec uses to settle.
    fn count_down(&mut self, state: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        let count = self.scope.get(state).map_err(fail_gc)?.length() - 1.0;
        self.scope
            .mutate_cell(state, |cell, _| cell.set_length(count))
            .map_err(fail_gc)?;
        Ok(count == 0.0)
    }

    fn bump_combinator_count(
        &mut self,
        state: Gc<'gc, JsCell>,
        delta: f64,
    ) -> Result<(), Fail<'gc>> {
        let count = self.scope.get(state).map_err(fail_gc)?.length() + delta;
        self.scope
            .mutate_cell(state, |cell, _| cell.set_length(count))
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Allocate the shared combinator state: the spec's `values` list starts
    /// empty and `remainingElementsCount` starts at 1 so that a synchronously
    /// misbehaving `then` cannot settle the capability before iteration ends.
    fn new_combinator_state(
        &mut self,
        capability: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let values = self.new_array()?;
        let values_cell = values
            .cell
            .ok_or_else(|| host("combinator values array without a cell"))?;
        let state = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE_COMBINATOR);
                cell.set_target(token.field(capability));
                cell.set_parent(token.field(values_cell));
                cell.set_length(1.0);
                cell
            })
            .map_err(fail_gc)?;
        Ok(state)
    }

    fn combinator_capability(
        &mut self,
        state: Gc<'gc, JsCell>,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let capability = self
            .scope
            .read_field(state, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("combinator state missing its capability"))?;
        if self.scope.get(capability).map_err(fail_gc)?.kind() != KIND_PROMISE_CAPABILITY {
            return Err(host("combinator state target is not a capability"));
        }
        Ok(capability)
    }

    fn combinator_values(&mut self, state: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let values = self
            .scope
            .read_field(state, |cell| cell.parent())
            .map_err(fail_gc)?
            .ok_or_else(|| host("combinator state missing its values array"))?;
        Ok(Val::from_cell(values))
    }

    /// One combinator element function with its own per-element record. The
    /// record carries the spec `[[AlreadyCalled]]` flag in `iter_done` and the
    /// spec `[[Index]]` in `number`, matching `CreateBuiltinFunction` with the
    /// internal slots of the element closures.
    fn make_element_function(
        &mut self,
        state: Gc<'gc, JsCell>,
        index: f64,
        native_id: u32,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let record = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE_ELEMENT);
                cell.set_target(token.field(state));
                cell.set_number(index);
                cell
            })
            .map_err(fail_gc)?;
        self.native_promise_function(native_id, 1, record)
    }

    /// The second `allSettled` callback of one element shares the first
    /// callback's record, so exactly one of the two can ever fire (ECMA-262
    /// §27.2.4.2.1, the shared `alreadyCalled` record).
    fn make_element_function_sharing(
        &mut self,
        state: Gc<'gc, JsCell>,
        index: f64,
        native_id: u32,
        sibling: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(sibling_fn) = sibling.cell else {
            return Err(host("settled element sibling without a cell"));
        };
        let record = self
            .scope
            .read_field(sibling_fn, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("settled element sibling missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind() != KIND_PROMISE_ELEMENT {
            return Err(host("settled element sibling target is not its record"));
        }
        debug_assert_eq!(
            self.scope.get(record).map_err(fail_gc)?.number(),
            index,
            "shared settled element record index"
        );
        let _ = state;
        self.native_promise_function(native_id, 1, record)
    }

    fn element_record(&mut self, callee: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("promise callback without a cell"));
        };
        let record = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise callback missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind() != KIND_PROMISE_ELEMENT {
            return Err(host("promise callback target is not its record"));
        }
        Ok(record)
    }

    fn read_extra_slot_field(
        &mut self,
        cell: Gc<'gc, JsCell>,
        selector: impl for<'a> Fn(&'a crate::cell::CellExtra) -> &'a Slot,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let Some(extra) = object.extra() else {
                return Ok(Val::undef());
            };
            let slot = selector(extra);
            (slot.imm, slot.edge.raw().raw())
        };
        self.value_from_parts(imm, raw)
    }

    /// A `thenFinally` or `catchFinally` closure capturing `onFinally` and the
    /// species constructor (ECMA-262 §27.2.5.3).
    fn make_finally_closure(
        &mut self,
        on_finally: Val<'gc>,
        ctor: Val<'gc>,
        fulfill: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let record = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE_ELEMENT);
                let extra = cell.extra_mut();
                write_slot(token, extra.promise_result_mut(), on_finally);
                write_slot(token, extra.capability_resolve_mut(), ctor);
                cell
            })
            .map_err(fail_gc)?;
        let native_id = if fulfill {
            N_PROMISE_FINALLY_THEN
        } else {
            N_PROMISE_FINALLY_CATCH
        };
        self.native_promise_function(native_id, 1, record)
    }

    /// The zero-length `valueThunk` or `thrower` closure created inside a
    /// `finally` closure (ECMA-262 §27.2.5.3).
    fn make_finally_thunk(
        &mut self,
        value: Val<'gc>,
        fulfill: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let record = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE_ELEMENT);
                write_slot(token, cell.extra_mut().promise_result_mut(), value);
                cell
            })
            .map_err(fail_gc)?;
        let native_id = if fulfill {
            N_PROMISE_VALUE_THUNK
        } else {
            N_PROMISE_REASON_THROWER
        };
        self.native_promise_function(native_id, 0, record)
    }

    /// `AggregateError ( errors, message [ , options ] )` (ECMA-262
    /// §20.5.7.1.1). Called as a function the constructor acts as its own
    /// `NewTarget`; subclass `prototype` properties select the instance
    /// prototype through `OrdinaryCreateFromConstructor`. `message` is only
    /// present as an own property when the argument is not `undefined`;
    /// `options.cause` follows `InstallErrorCause` (ECMA-262 §20.5.8.1).
    pub(crate) fn aggregate_error_constructor(
        &mut self,
        callee: Val<'gc>,
        errors: Val<'gc>,
        message: Val<'gc>,
        options: Val<'gc>,
        new_target: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let target = if construct { new_target } else { callee };
        let obj = self.make_aggregate_error_instance()?;
        let obj = crate::native::apply_new_target(self, obj, target)?;
        if !self.is_undefined(message) {
            let text = self.to_string(message)?;
            let message_val = self.new_string(&text)?;
            self.def_val(
                obj.cell
                    .ok_or_else(|| host("aggregate error without a cell"))?,
                &PKey::Str("message".into()),
                message_val,
                true,
                false,
                true,
            )?;
        }
        self.install_error_cause(obj, options)?;
        let errors_array = self.iterable_to_array(errors)?;
        self.def_val(
            obj.cell
                .ok_or_else(|| host("aggregate error without a cell"))?,
            &PKey::Str("errors".into()),
            errors_array,
            true,
            false,
            true,
        )?;
        Ok(obj)
    }

    /// `InstallErrorCause` (ECMA-262 §20.5.8.1): when options is an object with
    /// a `"cause"` property, the value becomes a non-enumerable own property.
    pub(crate) fn install_error_cause(
        &mut self,
        obj: Val<'gc>,
        options: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if !self.is_object(options)? {
            return Ok(());
        }
        let key = PKey::Str("cause".into());
        // ECMA-262 §20.5.8.1 step 1 is HasProperty — the full prototype walk
        // with every proxy trap — never an own-property test.
        if !self.has(options, &key)? {
            return Ok(());
        }
        let cause = self.get_str(options, "cause")?;
        let cell = obj
            .cell
            .ok_or_else(|| host("error object without a cell"))?;
        self.def_val(cell, &key, cause, true, false, true)?;
        Ok(())
    }

    /// A blank `AggregateError` instance with the intrinsic prototype. Own
    /// `name` and `message` properties are deliberately absent; both are
    /// inherited from `%AggregateError.prototype%` (ECMA-262 §20.5.7.4).
    /// `SuppressedError ( error, suppressed, message )` construction
    /// (ECMA-262 §20.5.8.3.1): an ordinary error-data instance branded
    /// `SuppressedError` whose own `error` and `suppressed` properties are
    /// non-enumerable data properties carrying the constructor arguments
    /// verbatim — no coercion — with `message` present only when given.
    pub(crate) fn suppressed_error_ctor(
        &mut self,
        error: Val<'gc>,
        suppressed: Val<'gc>,
        message: Val<'gc>,
        new_target: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        // The message conversion is user-visible and must run BEFORE the
        // error/suppressed installation — spec steps 3 through 5 order the
        // observable effects that way (ECMA-262 §20.5.8.1).
        let converted = if !self.is_undefined(message) {
            Some(self.to_string(message)?)
        } else {
            None
        };
        let obj = self.make_suppressed_error(error, suppressed, converted.as_deref())?;
        crate::native::apply_new_target(self, obj, new_target)?;
        Ok(obj)
    }

    /// The pairing instance `CreateSuppressedError` assembles internally
    /// (ECMA-262 §7.4.6): own `error`/`suppressed` data properties,
    /// non-enumerable, writable and configurable.
    pub(crate) fn make_suppressed_error(
        &mut self,
        error: Val<'gc>,
        suppressed: Val<'gc>,
        message: Option<&str>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.suppressed_error_proto;
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(crate::cell::KIND_ERROR);
                cell.set_proto(token.field(proto));
                cell.set_iter_done(true);
                cell.assign_name("SuppressedError");
                cell
            })
            .map_err(fail_gc)?;
        let obj = Val::from_cell(cell);
        if let Some(text) = message {
            let message_val = self.new_string(text)?;
            self.def_val(
                cell,
                &PKey::Str("message".into()),
                message_val,
                true,
                false,
                true,
            )?;
        }
        for (key, value) in [("error", error), ("suppressed", suppressed)] {
            self.def_val(cell, &PKey::Str(key.into()), value, true, false, true)?;
        }
        Ok(obj)
    }

    fn make_aggregate_error_instance(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.aggregate_error_proto;
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(crate::cell::KIND_ERROR);
                cell.set_proto(token.field(proto));
                // The error-data brand, matching `make_error`: the inherited
                // `stack` accessor answers a string only for branded instances.
                cell.set_iter_done(true);
                cell.assign_name("AggregateError");
                cell
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    /// The internally constructed `AggregateError` object of `Promise.any`
    /// (ECMA-262 §27.2.4.3.1): a fresh instance whose only data property is the
    /// non-enumerable `errors` array. The constructor is not observable here.
    fn new_aggregate_error(&mut self, errors: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let obj = self.make_aggregate_error_instance()?;
        self.def_val(
            obj.cell
                .ok_or_else(|| host("aggregate error without a cell"))?,
            &PKey::Str("errors".into()),
            errors,
            true,
            false,
            true,
        )?;
        Ok(obj)
    }

    /// `GetIterator(errors, sync)` plus `IteratorToList` feeding
    /// `CreateArrayFromList` (ECMA-262 §7.4.4, §20.5.7.1.1, §7.3.17). Elements
    /// land in index order in a fresh array; abrupt completions propagate
    /// without closing, matching `IteratorToList`.
    fn iterable_to_array(&mut self, iterable: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let mut record = self.get_iterator_record(iterable)?;
        let array = self.new_array()?;
        while let Some(value) = self.iterator_step_value(&mut record)? {
            self.create_data_push(array, value)?;
        }
        Ok(array)
    }

    /// `Invoke ( V, "then", args )` limited to the one method name the
    /// combinators use (ECMA-262 §7.3.20).
    fn invoke_method(
        &mut self,
        obj: Val<'gc>,
        name: &str,
        args: &[Val<'gc>],
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let method = self.get_str(obj, name)?;
        if !self.is_callable(method)? {
            return Err(self.type_error("Invoked method is not callable"));
        }
        self.call_value(method, obj, args, CallMode::Call)
    }

    /// `GetIterator ( obj, sync )` (ECMA-262 §7.4.4). The `[[NextMethod]]` is
    /// read exactly once here and reused for every step, as the spec requires.
    fn get_iterator_record(&mut self, src: Val<'gc>) -> Result<IterRecord<'gc>, Fail<'gc>> {
        let method = self.get(src, PKey::Sym(crate::native::SYM_ITERATOR), src)?;
        if !self.is_callable(method)? {
            return Err(self.type_error("Value is not iterable"));
        }
        let iterator = self.call_value(method, src, &[], CallMode::Call)?;
        if !self.is_object(iterator)? {
            return Err(self.type_error("Iterator is not an object"));
        }
        let next = self.get_str(iterator, "next")?;
        Ok(IterRecord {
            iterator,
            next,
            done: false,
        })
    }

    /// `IteratorStepValue` (ECMA-262 §7.4.10) over `IteratorStep` (§7.4.9) and
    /// `IteratorNext` (§7.4.7), with exact `[[Done]]` bookkeeping: a throwing
    /// `next` call or a non-object result leaves `[[Done]]` false, while a
    /// throwing `done` or `value` read, or a truthy `done`, sets it — which
    /// decides whether the combinator shell performs `IteratorClose`.
    /// `Ok(None)` is the spec's `done` result.
    fn iterator_step_value(
        &mut self,
        record: &mut IterRecord<'gc>,
    ) -> Result<Option<Val<'gc>>, Fail<'gc>> {
        let result = self.call_value(record.next, record.iterator, &[], CallMode::Call)?;
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator result is not an object"));
        }
        let done_val = match self.get_str(result, "done") {
            Ok(value) => value,
            Err(fail @ Fail::Throw(_)) => {
                record.done = true;
                return Err(fail);
            }
            Err(fail @ Fail::Host(_)) => return Err(fail),
        };
        if self.to_boolean(done_val)? {
            record.done = true;
            return Ok(None);
        }
        match self.get_str(result, "value") {
            Ok(value) => Ok(Some(value)),
            Err(fail @ Fail::Throw(_)) => {
                record.done = true;
                Err(fail)
            }
            Err(fail @ Fail::Host(_)) => Err(fail),
        }
    }

    /// `IteratorClose ( record, completion )` for the only case the combinators
    /// use: `completion` is always a throw completion, so the original error is
    /// always the result (ECMA-262 §7.4.11 step ordering). The `return` method
    /// is still invoked for its side effects; its errors, a throwing `return`
    /// getter, and a non-object close result are all superseded by the original
    /// throw exactly as the spec orders the completion checks.
    fn iterator_close_preserving_throw(&mut self, record: &IterRecord<'gc>) {
        let close_result = (|| {
            let ret = self.get_str(record.iterator, "return")?;
            if !self.is_callable(ret)? {
                return Ok(());
            }
            let result = self.call_value(ret, record.iterator, &[], CallMode::Call)?;
            if !self.is_object(result)? {
                return Err(self.type_error("Iterator close returned a non-object"));
            }
            Ok(())
        })();
        drop(close_result);
    }

    /// Allocate the intrinsic result promise of an async function activation.
    /// Async function completion deliberately uses `%Promise%`, never a species
    /// or a user-visible constructor lookup (ECMA-262 §27.7.5.1).
    pub(crate) fn new_async_promise(&mut self) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let proto = self.promise_proto;
        self.scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE);
                cell.set_proto(token.field(proto));
                cell.set_primitive_id(PROMISE_PENDING);
                cell
            })
            .map_err(fail_gc)
    }

    pub(crate) fn async_resolve_result(
        &mut self,
        promise: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.resolve_promise(promise, value)
    }

    pub(crate) fn async_reject_result(
        &mut self,
        promise: Gc<'gc, JsCell>,
        reason: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.reject_promise(promise, reason)
    }

    /// `Await` (ECMA-262 §25.7.5.1). The operand is first assimilated through
    /// `PromiseResolve(%Promise%, value)`. The current bytecode frame is then
    /// flattened into a GC cell, attached as the fulfillment and rejection
    /// reactions, removed from the Rust control stack, and the async result
    /// promise is delivered as the original call result.
    /// The fulfillment value of an async module evaluation, or the rejection
    /// as a throw. The promise is the script frame's result promise.
    /// `PerformPromiseThen` reactions that resume cyclic-module parents when an
    /// async module body settles (ECMA-262 §16.2.1.6.1.3.2).
    pub(crate) fn watch_module_evaluation(
        &mut self,
        module: u32,
        promise: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let promise_root = vm.root_cell(promise);
            let fulfill =
                vm.module_reaction(N_MODULE_EVAL_FULFILLED, module, promise_root.get(vm))?;
            let fulfill_root = vm.root_native(fulfill);
            let reject =
                vm.module_reaction(N_MODULE_EVAL_REJECTED, module, promise_root.get(vm))?;
            let reject_root = vm.root_native(reject);
            let intrinsic = Val::from_cell(vm.promise_ctor);
            let capability = vm.new_promise_capability(intrinsic)?;
            vm.perform_promise_then(
                Val::from_cell(promise_root.get(vm)),
                fulfill_root.get(vm),
                reject_root.get(vm),
                capability,
            )
        })
    }

    fn module_reaction(
        &mut self,
        native_id: u32,
        module: u32,
        promise: Gc<'gc, JsCell>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.function_proto;
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_FUNCTION);
                cell.set_proto(token.field(proto));
                cell.set_native_id(native_id);
                cell.set_primitive_id(module);
                cell.set_target(token.field(promise));
                cell.set_length(1.0);
                cell
            })
            .map_err(fail_gc)?;
        Ok(Val::from_cell(cell))
    }

    pub(crate) fn module_eval_reaction(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejected: bool,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("module evaluation reaction is not a constructor"));
        }
        let index = self.module_reaction_index(callee)?;
        if rejected {
            self.async_module_rejected(index, argument)?;
        } else {
            self.async_module_fulfilled(index)?;
        }
        Ok(Val::undef())
    }

    /// Settlement state of an async module evaluation promise.
    pub(crate) fn async_evaluation_state(
        &mut self,
        promise: Gc<'gc, JsCell>,
    ) -> Result<Option<Result<Val<'gc>, Val<'gc>>>, Fail<'gc>> {
        let (state, imm, raw) = {
            let cell = self.scope.get(promise).map_err(fail_gc)?;
            (
                cell.primitive_id(),
                cell.promise_result_imm(),
                cell.promise_result_field().raw().raw(),
            )
        };
        let value = self.value_from_parts(imm, raw)?;
        if state == PROMISE_FULFILLED {
            return Ok(Some(Ok(value)));
        }
        if state == PROMISE_REJECTED {
            return Ok(Some(Err(value)));
        }
        Ok(None)
    }

    pub(crate) fn op_await(&mut self, dst: u32, src: u32) -> Result<(), Fail<'gc>> {
        self.await_with_reject_handler(dst, src, N_ASYNC_RESUME_REJECT)
    }

    /// `op_await` variant for async disposal results: identical suspension
    /// except the rejection continuation merges the failure into the
    /// finally frame's pending completion instead of raising it.
    pub(crate) fn op_await_dispose(&mut self, dst: u32, src: u32) -> Result<(), Fail<'gc>> {
        self.await_with_reject_handler(dst, src, crate::native::N_DISPOSE_AWAIT_REJECT)
    }

    fn await_with_reject_handler(
        &mut self,
        dst: u32,
        src: u32,
        reject_native_id: u32,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let value = vm.read_reg(src)?;
            let intrinsic = Val::from_cell(vm.promise_ctor);
            let promise = vm.promise_resolve_op(intrinsic, value)?;
            let promise_root = vm.root_native(promise);
            let continuation = vm.capture_async_frame(dst)?;
            let cont_root = vm.root_cell(continuation);
            let fulfill =
                vm.native_promise_function(N_ASYNC_RESUME_FULFILL, 1, cont_root.get(vm))?;
            let fulfill_root = vm.root_native(fulfill);
            let reject = vm.native_promise_function(reject_native_id, 1, cont_root.get(vm))?;
            let reject_root = vm.root_native(reject);
            let intrinsic = Val::from_cell(vm.promise_ctor);
            let capability = vm.new_promise_capability(intrinsic)?;
            vm.perform_promise_then(
                promise_root.get(vm),
                fulfill_root.get(vm),
                reject_root.get(vm),
                capability,
            )?;
            vm.finish_async_suspend()
        })
    }

    pub(crate) fn capture_async_frame(
        &mut self,
        resume_dst: u32,
    ) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let frame_index = self
            .frames
            .len()
            .checked_sub(1)
            .ok_or_else(|| host("await without a frame"))?;
        let frame = &self.frames[frame_index];
        // Async frames serialize their result promise as the back-reference;
        // generator frames serialize the generator object. The slot is opaque
        // to the frame format — each resume path interprets its own kind.
        let back_ref = if let Some(promise) = frame.async_promise {
            promise
        } else if let Some(generator) = frame.generator {
            generator
        } else {
            return Err(host("suspension escaped both async and generator frames"));
        };
        let result_promise = back_ref;
        let env_base = frame.env_base;
        let arg_base = frame.arg_base;
        let mark_base = frame.mark_base;
        if env_base > self.envs.len()
            || arg_base > self.arg_stack.len()
            || mark_base > self.marks.len()
        {
            return Err(host("async frame shared-stack base is out of range"));
        }
        let func = frame.func;
        let pc = u32::try_from(frame.pc).map_err(|_| host("async frame pc exceeds u32"))?;
        let flags = (if frame.strict { CONT_STRICT } else { 0 })
            | (if frame.derived { CONT_DERIVED } else { 0 })
            | (if frame.constructing {
                CONT_CONSTRUCTING
            } else {
                0
            })
            | (if frame.this_uninit {
                CONT_THIS_UNINIT
            } else {
                0
            })
            | (if frame.first_env_done {
                CONT_FIRST_ENV
            } else {
                0
            })
            | CONT_SUSPENDED;
        let this = Val {
            bits: frame.this_bits,
            cell: frame.this_cell,
        };
        let new_target = frame.new_target;
        let callee = frame.callee;
        let completion = frame.completion;
        let captured_env = frame.captured_env.map_or_else(Val::undef, Val::from_cell);
        let exception_present = self.exception.is_some();
        let exception = self.exception.unwrap_or_else(Val::undef);
        let envs: Vec<Gc<'gc, JsCell>> = self.envs[env_base..].to_vec();
        let args: Vec<Val<'gc>> = frame.args.clone();
        let arg_stack: Vec<Val<'gc>> = self.arg_stack[arg_base..].to_vec();
        let marks: Vec<usize> = self.marks[mark_base..]
            .iter()
            .map(|mark| mark.saturating_sub(arg_base))
            .collect();
        let tries: Vec<SavedTryRec> = frame
            .tries
            .iter()
            .map(|rec| {
                (
                    rec.start_pc,
                    rec.catch_pc,
                    rec.finally_pc,
                    rec.end_pc,
                    rec.env_len.saturating_sub(env_base),
                    rec.arg_len.saturating_sub(arg_base),
                    rec.mark_len.saturating_sub(mark_base),
                    match rec.phase {
                        Phase::Trying => 0,
                        Phase::InCatch => 1,
                        Phase::InFinally => 2,
                    },
                )
            })
            .collect();
        let (pending_tag, pending_a, pending_b) = match frame.pending {
            Pending::None => (0, Val::undef(), Val::undef()),
            Pending::Normal => (1, Val::undef(), Val::undef()),
            Pending::Throw(value) | Pending::Return(value) => (
                if matches!(frame.pending, Pending::Throw(_)) {
                    2
                } else {
                    3
                },
                value,
                Val::undef(),
            ),
            Pending::Unwind { depth, pc } => (4, cont_u32(depth), cont_u32(pc)),
        };
        let regs = frame.regs.clone();
        let (var_env_tag, var_env_value) = match frame.var_env {
            super::VariableEnv::Global => (0, Val::undef()),
            super::VariableEnv::Declarative(env) => (1, Val::from_cell(env)),
        };
        let promise_value = Val::from_cell(result_promise);
        self.scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_ASYNC_CONTINUATION);
                let mut index = 0_u32;
                cont_put(&mut cell, token, &mut index, Val::number(CONT_MAGIC));
                cont_put(&mut cell, token, &mut index, cont_u32(func));
                cont_put(&mut cell, token, &mut index, cont_u32(pc));
                cont_put(&mut cell, token, &mut index, cont_u32(resume_dst));
                cont_put(&mut cell, token, &mut index, cont_u32(flags));
                cont_put(&mut cell, token, &mut index, this);
                cont_put(&mut cell, token, &mut index, new_target);
                cont_put(&mut cell, token, &mut index, callee);
                cont_put(&mut cell, token, &mut index, completion);
                cont_put(&mut cell, token, &mut index, promise_value);
                cont_put(&mut cell, token, &mut index, captured_env);
                cont_put(&mut cell, token, &mut index, Val::bool(exception_present));
                cont_put(&mut cell, token, &mut index, exception);
                cont_put(&mut cell, token, &mut index, cont_num(envs.len()));
                for env in envs {
                    cont_put(&mut cell, token, &mut index, Val::from_cell(env));
                }
                cont_put(&mut cell, token, &mut index, cont_num(args.len()));
                for value in args {
                    cont_put(&mut cell, token, &mut index, value);
                }
                cont_put(&mut cell, token, &mut index, cont_num(arg_stack.len()));
                for value in arg_stack {
                    cont_put(&mut cell, token, &mut index, value);
                }
                cont_put(&mut cell, token, &mut index, cont_num(marks.len()));
                for mark in marks {
                    cont_put(&mut cell, token, &mut index, cont_num(mark));
                }
                cont_put(&mut cell, token, &mut index, cont_num(tries.len()));
                for (start_pc, catch_pc, finally_pc, end_pc, env_len, arg_len, mark_len, phase) in
                    tries
                {
                    cont_put(&mut cell, token, &mut index, cont_u32(start_pc));
                    cont_put(&mut cell, token, &mut index, cont_u32(catch_pc));
                    cont_put(&mut cell, token, &mut index, cont_u32(finally_pc));
                    cont_put(&mut cell, token, &mut index, cont_u32(end_pc));
                    cont_put(&mut cell, token, &mut index, cont_num(env_len));
                    cont_put(&mut cell, token, &mut index, cont_num(arg_len));
                    cont_put(&mut cell, token, &mut index, cont_num(mark_len));
                    cont_put(&mut cell, token, &mut index, cont_u32(phase));
                }
                cont_put(&mut cell, token, &mut index, cont_u32(pending_tag));
                cont_put(&mut cell, token, &mut index, pending_a);
                cont_put(&mut cell, token, &mut index, pending_b);
                cont_put(&mut cell, token, &mut index, cont_num(regs.slot_count()));
                for &value in regs.slots() {
                    cont_put(&mut cell, token, &mut index, value);
                }
                cont_put(&mut cell, token, &mut index, cont_u32(var_env_tag));
                cont_put(&mut cell, token, &mut index, var_env_value);
                cell.set_iter_done(false);
                cell
            })
            .map_err(fail_gc)
    }

    fn finish_async_suspend(&mut self) -> Result<(), Fail<'gc>> {
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| host("await without a frame"))?;
        self.envs.truncate(frame.entry_envs);
        self.arg_stack.truncate(frame.arg_base);
        self.marks.truncate(frame.mark_base);
        let Some(promise) = frame.async_promise else {
            // Async generator frames suspend at `await` without an async result
            // promise: the generator object was delivered when the machine
            // started, and resumption flows through the queue machine instead
            // (ECMA-262 §27.6.3.3). Nothing is owed to a caller here.
            if frame.generator.is_some() {
                return Ok(());
            }
            return Err(host("suspended frame is not async"));
        };
        if frame.async_suspended {
            return Ok(());
        }
        self.store_result(frame.return_dst, Val::from_cell(promise))
    }

    pub(crate) fn continuation_values(
        &self,
        continuation: Gc<'gc, JsCell>,
    ) -> Result<Vec<Val<'gc>>, Fail<'gc>> {
        let parts: Vec<(u32, u64, u32)> = {
            let cell = self.scope.get(continuation).map_err(fail_gc)?;
            if cell.kind() != KIND_ASYNC_CONTINUATION {
                return Err(host("async reaction target is not a continuation"));
            }
            let mut parts = Vec::new();
            if let Some(map) = cell.elements_map() {
                map.for_each_in_order(|index, slot| {
                    parts.push((index, slot.slot.imm, slot.slot.edge.raw().raw()));
                });
            }
            parts
        };
        let mut values = Vec::new();
        for (expected, (index, imm, raw)) in parts.iter().enumerate() {
            if usize::try_from(*index).ok() != Some(expected) {
                return Err(host("async continuation slots are not dense"));
            }
            values.push(self.value_from_parts(*imm, *raw)?);
        }
        Ok(values)
    }

    /// Native resumption closure for one async continuation. Fulfillment writes
    /// the value into the `await` destination; rejection rethrows the reason at
    /// the suspension point so ordinary `catch` / `finally` bytecode handles it.
    pub(crate) fn async_resume(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("An async continuation is not a constructor"));
        }
        let Some(function) = callee.cell else {
            return Err(host("async continuation closure without a cell"));
        };
        let continuation = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("async continuation closure missing its state"))?;
        if self.scope.get(continuation).map_err(fail_gc)?.kind() != KIND_ASYNC_CONTINUATION {
            return Err(host("async reaction target is not a continuation"));
        }
        if self.scope.get(continuation).map_err(fail_gc)?.iter_done() {
            return Ok(Val::undef());
        }
        self.scope
            .mutate_cell(continuation, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        let values = self.continuation_values(continuation)?;
        let (depth, resume_dst) = self.restore_async_frame(&values)?;
        if rejection {
            self.exception = Some(argument);
            self.raise()?;
        } else {
            self.write_reg(resume_dst, argument)?;
        }
        if self.frames.len() > depth {
            self.run_until(depth)?;
        }
        Ok(Val::undef())
    }

    /// Rejection continuation for an async disposal await: the failure is
    /// the disposal result, which DisposeResources merges into the
    /// completion already in flight — chaining through SuppressedError over
    /// a pending throw, superseding anything else — rather than raising at
    /// the await point like an ordinary rejection (ECMA-262 §7.4.7).
    pub(crate) fn dispose_await_reject(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        construct: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        if construct {
            return Err(self.type_error("An async continuation is not a constructor"));
        }
        let Some(function) = callee.cell else {
            return Err(host("dispose continuation closure without a cell"));
        };
        let continuation = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("dispose continuation closure missing its state"))?;
        if self.scope.get(continuation).map_err(fail_gc)?.iter_done() {
            return Ok(Val::undef());
        }
        self.scope
            .mutate_cell(continuation, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        let values = self.continuation_values(continuation)?;
        let (depth, resume_dst) = self.restore_async_frame(&values)?;
        // Merge into the restored frame's pending completion, then resume as
        // though the await completed: FinallyEnd re-raises the accumulated
        // chain once the remaining disposals have run.
        let mut merged = crate::exec::Pending::Throw(argument);
        if let Some(frame) = self.frames.last() {
            match frame.pending {
                crate::exec::Pending::Throw(suppressed) => {
                    merged = crate::exec::Pending::Throw(
                        self.make_suppressed_error(argument, suppressed, None)?,
                    );
                }
                crate::exec::Pending::None
                | crate::exec::Pending::Normal
                | crate::exec::Pending::Return(_)
                | crate::exec::Pending::Unwind { .. } => {}
            }
        }
        if let Some(frame) = self.frames.last_mut() {
            frame.pending = merged;
        }
        self.write_reg(resume_dst, Val::undef())?;
        if self.frames.len() > depth {
            self.run_until(depth)?;
        }
        Ok(Val::undef())
    }

    fn continuation_number(&self, value: Val<'gc>) -> Result<f64, Fail<'gc>> {
        self.as_number(value)
            .ok_or_else(|| host("async continuation scalar is not a number"))
    }

    fn continuation_u32(&self, value: Val<'gc>) -> Result<u32, Fail<'gc>> {
        let number = self.continuation_number(value)?;
        if number < 0.0 || number > f64::from(u32::MAX) || number.fract() != 0.0 {
            return Err(host("async continuation scalar is outside u32"));
        }
        Ok(number as u32)
    }

    fn continuation_usize(&self, value: Val<'gc>) -> Result<usize, Fail<'gc>> {
        usize::try_from(self.continuation_u32(value)?)
            .map_err(|_| host("async continuation scalar overflows usize"))
    }

    pub(crate) fn restore_async_frame(
        &mut self,
        values: &[Val<'gc>],
    ) -> Result<(usize, u32), Fail<'gc>> {
        let mut index = 0_usize;
        let take = |values: &[Val<'gc>], index: &mut usize| -> Result<Val<'gc>, Fail<'gc>> {
            let value = values
                .get(*index)
                .copied()
                .ok_or_else(|| host("truncated async continuation"))?;
            *index = index.saturating_add(1);
            Ok(value)
        };
        if self.continuation_number(take(values, &mut index)?)? != CONT_MAGIC {
            return Err(host("bad async continuation magic"));
        }
        let func = self.continuation_u32(take(values, &mut index)?)?;
        let pc = self.continuation_usize(take(values, &mut index)?)?;
        let resume_dst = self.continuation_u32(take(values, &mut index)?)?;
        let flags = self.continuation_u32(take(values, &mut index)?)?;
        let this = take(values, &mut index)?;
        let new_target = take(values, &mut index)?;
        let callee = take(values, &mut index)?;
        let completion = take(values, &mut index)?;
        let promise_value = take(values, &mut index)?;
        let captured_env_value = take(values, &mut index)?;
        let exception_present = take(values, &mut index)?.bits == crate::value::bool_bits(true);
        let exception = take(values, &mut index)?;
        let back_cell = promise_value
            .cell
            .ok_or_else(|| host("continuation missing its back-reference"))?;
        let (result_promise, generator_owner) = if self.kind(back_cell)? == KIND_GENERATOR {
            (None, Some(back_cell))
        } else {
            (Some(back_cell), None)
        };
        let captured_env = match captured_env_value.cell {
            Some(env) if self.kind(env)? == KIND_ENV => Some(env),
            _ => None,
        };
        let env_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut envs = Vec::with_capacity(env_count);
        for _ in 0..env_count {
            let value = take(values, &mut index)?;
            let Some(env) = value.cell else {
                return Err(host("async continuation environment is not a cell"));
            };
            envs.push(env);
        }
        let arg_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut args = Vec::with_capacity(arg_count);
        for _ in 0..arg_count {
            args.push(take(values, &mut index)?);
        }
        let stack_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut stack = Vec::with_capacity(stack_count);
        for _ in 0..stack_count {
            stack.push(take(values, &mut index)?);
        }
        let mark_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut marks = Vec::with_capacity(mark_count);
        for _ in 0..mark_count {
            marks.push(self.continuation_usize(take(values, &mut index)?)?);
        }
        let try_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut tries = Vec::with_capacity(try_count);
        for _ in 0..try_count {
            let start_pc = self.continuation_u32(take(values, &mut index)?)?;
            let catch_pc = self.continuation_u32(take(values, &mut index)?)?;
            let finally_pc = self.continuation_u32(take(values, &mut index)?)?;
            let end_pc = self.continuation_u32(take(values, &mut index)?)?;
            let env_len = self.continuation_usize(take(values, &mut index)?)?;
            let arg_len = self.continuation_usize(take(values, &mut index)?)?;
            let mark_len = self.continuation_usize(take(values, &mut index)?)?;
            let phase = match self.continuation_u32(take(values, &mut index)?)? {
                0 => Phase::Trying,
                1 => Phase::InCatch,
                2 => Phase::InFinally,
                _ => return Err(host("bad async continuation try phase")),
            };
            tries.push((
                start_pc, catch_pc, finally_pc, end_pc, env_len, arg_len, mark_len, phase,
            ));
        }
        let pending_tag = self.continuation_u32(take(values, &mut index)?)?;
        let pending_a = take(values, &mut index)?;
        let pending_b = take(values, &mut index)?;
        let pending = match pending_tag {
            0 => Pending::None,
            1 => Pending::Normal,
            2 => Pending::Throw(pending_a),
            3 => Pending::Return(pending_a),
            4 => Pending::Unwind {
                depth: self.continuation_u32(pending_a)?,
                pc: self.continuation_u32(pending_b)?,
            },
            _ => return Err(host("bad async continuation pending tag")),
        };
        let reg_count = self.continuation_usize(take(values, &mut index)?)?;
        let mut regs = Vec::with_capacity(reg_count);
        for _ in 0..reg_count {
            regs.push(take(values, &mut index)?);
        }
        let var_env_tag = self.continuation_u32(take(values, &mut index)?)?;
        let var_env_value = take(values, &mut index)?;
        let var_env = match var_env_tag {
            0 => super::VariableEnv::Global,
            1 => {
                let Some(env) = var_env_value.cell else {
                    return Err(host(
                        "async continuation variable environment is not a cell",
                    ));
                };
                if self.kind(env)? != KIND_ENV {
                    return Err(host(
                        "async continuation variable environment has the wrong kind",
                    ));
                }
                super::VariableEnv::Declarative(env)
            }
            _ => return Err(host("bad async continuation variable environment tag")),
        };
        if index != values.len() {
            return Err(host("trailing async continuation slots"));
        }
        let meta = self.meta(func)?;
        if regs.len() != value::u32_as_usize(meta.registers) {
            return Err(host("async continuation register count mismatch"));
        }
        let regs = crate::frame::Registers::from_slots(regs);
        let slots_below = self.live_slots();
        let depth = self.frames.len();
        let env_base = self.envs.len();
        let arg_base = self.arg_stack.len();
        let mark_base = self.marks.len();
        self.envs.extend(envs);
        self.arg_stack.extend(stack);
        self.marks
            .extend(marks.into_iter().map(|mark| mark.saturating_add(arg_base)));
        self.frames.push(Frame {
            func,
            pc,
            regs,
            env_base,
            entry_envs: env_base,
            this_bits: this.bits,
            this_cell: this.cell,
            this_uninit: flags & CONT_THIS_UNINIT != 0,
            new_target,
            callee,
            captured_env,
            first_env_done: flags & CONT_FIRST_ENV != 0,
            return_dst: super::NO_DST,
            tries: tries
                .into_iter()
                .map(
                    |(
                        start_pc,
                        catch_pc,
                        finally_pc,
                        end_pc,
                        env_len,
                        arg_len,
                        mark_len,
                        phase,
                    )| {
                        TryRec {
                            start_pc,
                            catch_pc,
                            finally_pc,
                            end_pc,
                            env_len: env_len.saturating_add(env_base),
                            arg_len: arg_len.saturating_add(arg_base),
                            mark_len: mark_len.saturating_add(mark_base),
                            phase,
                        }
                    },
                )
                .collect(),
            pending,
            completion,
            strict: flags & CONT_STRICT != 0,
            derived: flags & CONT_DERIVED != 0,
            constructing: flags & CONT_CONSTRUCTING != 0,
            args,
            var_env,
            param_phase: false,
            eval_frame: false,
            classic_script: false,
            this_owner: None,
            in_function: true,
            super_property: callee
                .cell
                .map(|cell| {
                    self.scope
                        .read_field(cell, |object| object.home())
                        .map(|home| home.is_some())
                        .unwrap_or(false)
                })
                .unwrap_or(false),
            super_call: false,
            async_promise: result_promise,
            generator: generator_owner,
            async_suspended: flags & CONT_SUSPENDED != 0,
            arg_base,
            mark_base,
            native_depth: self.native_callees.len(),
            slots_below,
        });
        self.exception = if exception_present {
            Some(exception)
        } else {
            None
        };
        Ok((depth, resume_dst))
    }

    fn value_from_parts(&self, imm: u64, raw: u32) -> Result<Val<'gc>, Fail<'gc>> {
        if raw == 0 {
            return Ok(Val::bits(imm));
        }
        let cell = self.cell_from_raw(raw)?;
        Ok(Val::from_cell(cell))
    }

    fn cell_from_raw(&self, raw: u32) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        if raw == 0 {
            return Err(host("missing promise object edge"));
        }
        self.scope
            .handle_from_live::<JsCell>(CompressedPtr::from_raw(raw))
            .map_err(fail_gc)
    }

    // ---- Generators (ECMA-262 §27.3) ----
    //
    // A generator object stores its state machine in `iter_index`
    // (0 suspended-start, 1 suspended-yield, 2 completed) and the reentrancy
    // guard in `iter_done`. The captured continuation lives behind the
    // `target` edge; the yielded or returned value awaiting collection lives
    // in `promise_result`. Before the first `next`, the initial call inputs
    // are lazy: `func_id`, the closure `env`, the receiver in
    // `captured_this`, the callee closure behind `parent`, and the argument
    // list in `entries` — the frame only materializes on first resumption.

    /// `GeneratorStart` boundary (ECMA-262 §27.3.1.1): declaration
    /// instantiation has completed eagerly in the running frame; capture it
    /// into a fresh generator object and deliver the object as the call
    /// result. The body only executes when the consumer first resumes.
    pub(crate) fn op_generator_start(&mut self) -> Result<(), Fail<'gc>> {
        let callee = {
            let frame = self
                .frames
                .last()
                .ok_or_else(|| host("generator start without a frame"))?;
            frame.callee
        };
        // Spec: the generator's prototype is the value of the function's
        // `prototype` property, falling back to %GeneratorPrototype% when
        // that value is not an object (ECMA-262 §27.3.1.1 step 2).
        let proto_prop = self.get_str(callee, "prototype")?;
        let proto_cell = if self.is_object(proto_prop)? {
            proto_prop.cell
        } else {
            None
        };
        let is_async_gen = match callee.cell {
            Some(cell) => {
                let func_id = self.scope.get(cell).map_err(fail_gc)?.func_id();
                let meta = self.meta(func_id)?;
                meta.is_async && meta.is_generator
            }
            None => false,
        };
        let fallback = if is_async_gen {
            self.async_generator_proto
        } else {
            self.generator_proto
        };
        // GetPrototypeFromConstructor resolution: when `g.prototype` is not an
        // object the intrinsic comes from the generator function's own realm
        // (ECMA-262 §10.1.10 step 3, §27.3.1.1 step 2), not from the realm
        // that happens to be calling `g()`.
        let fallback = match self.realm_twin_proto(fallback, callee)? {
            Some(twin) => twin,
            None => fallback,
        };
        let generator = self.alloc_with(|token| {
            let mut cell = JsCell::blank(KIND_GENERATOR);
            cell.set_proto(match proto_cell {
                Some(proto) => token.field(proto),
                None => token.field(fallback),
            });
            cell.set_iter_index(0);
            cell.set_iter_done(false);
            if is_async_gen {
                cell.set_primitive_id(1);
            }
            cell
        })?;
        // The capture serializes the generator object as its back-reference,
        // so the object must be attached to the frame before capture.
        if let Some(frame) = self.frames.last_mut() {
            frame.generator = Some(generator);
        }
        // NO_DST as the resume register discards the first `next` argument:
        // no yield is waiting when the body starts (ECMA-262 §27.3.3.2).
        let continuation = self.capture_async_frame(NO_DST)?;
        let frame = self
            .frames
            .last()
            .ok_or_else(|| host("generator start without a frame"))?;
        let entry_envs = frame.entry_envs;
        let arg_base = frame.arg_base;
        let mark_base = frame.mark_base;
        let return_dst = frame.return_dst;
        self.scope
            .mutate_cell(generator, |cell, token| {
                cell.set_target(token.field(continuation));
            })
            .map_err(fail_gc)?;
        self.envs.truncate(entry_envs);
        self.arg_stack.truncate(arg_base);
        self.marks.truncate(mark_base);
        self.frames.pop();
        self.store_result(return_dst, Val::from_cell(generator))
    }

    /// `yield` (ECMA-262 §27.3.3.3): capture the frame into the generator
    /// object, deposit the yielded value, and unwind to the resumer. The
    /// resume register `dst` receives the next `next()` argument.
    pub(crate) fn op_yield(&mut self, dst: u32, src: u32, delegate: bool) -> Result<(), Fail<'gc>> {
        let value = self.read_reg(src)?;
        if delegate {
            return self.op_yield_delegate(dst, value);
        }
        let generator = {
            let frame = self
                .frames
                .last()
                .ok_or_else(|| host("yield without a frame"))?;
            frame
                .generator
                .ok_or_else(|| host("yield bytecode escaped a generator frame"))?
        };
        let continuation = self.capture_async_frame(dst)?;
        let frame = self
            .frames
            .last()
            .ok_or_else(|| host("yield without a frame"))?;
        let entry_envs = frame.entry_envs;
        let arg_base = frame.arg_base;
        let mark_base = frame.mark_base;
        self.scope
            .mutate_cell(generator, |cell, token| {
                cell.set_target(token.field(continuation));
                write_slot(token, cell.extra_mut().promise_result_mut(), value);
                cell.set_iter_index(1);
            })
            .map_err(fail_gc)?;
        self.envs.truncate(entry_envs);
        self.arg_stack.truncate(arg_base);
        self.marks.truncate(mark_base);
        self.frames.pop();
        if self.is_async_generator(generator)? {
            // ECMA-262 §27.6.3.7 `AsyncGeneratorYield`: the yielded value is
            // awaited before the head-of-queue request settles — a yielded
            // promise's fulfillment becomes the result value and its rejection
            // rejects the request (yield Promise.reject(x) ~ throw x).
            self.agen_yield_settle(generator, value)?;
        }
        Ok(())
    }

    /// `AsyncGeneratorYield` settlement: the yielded value passes through the
    /// promise resolution procedure; fulfillment and rejection continuations
    /// carry the generator so the head request settles exactly once the value
    /// resolves (ECMA-262 §27.6.3.7 steps 7–10).
    fn agen_yield_settle(
        &mut self,
        generator: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator is not an object"))
            };
            let value = vm.root_native(value);
            // Every yield value awaits through the promise machinery, primitives
            // included — the unwrap hop is what makes resolution asynchronous,
            // so reactions attached after the method returns still observe the
            // queue order the requests settled in (ECMA-262 §27.6.3.7 steps 7-10).
            let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
            let resolved = vm.promise_resolve_op(intrinsic.get(vm), value.get(vm))?;
            let resolved = vm.root_native(resolved);
            // The closures carry the generator itself as their native target —
            // `agen_yield_continue` reads exactly that slot.
            let fulfill =
                vm.native_promise_function(N_AGEN_YIELD_FULFILL, 1, fresh_generator(vm)?)?;
            let reject =
                vm.native_promise_function(N_AGEN_YIELD_REJECT, 1, fresh_generator(vm)?)?;
            let fulfill = vm.root_native(fulfill);
            let reject = vm.root_native(reject);
            let capability = vm.new_promise_capability(intrinsic.get(vm))?;
            vm.perform_promise_then(
                resolved.get(vm),
                fulfill.get(vm),
                reject.get(vm),
                capability,
            )
        })
    }

    /// Continuation for a settled yield value: `state.target` is the generator
    /// and the queue head resolves with the value or rejects with the reason.
    pub(crate) fn agen_yield_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.agen_yield_continue_done(callee, argument, rejection, false)
    }

    /// Shared yield/return continuation: the `done` flag distinguishes a
    /// yield resolution from a return completion — both settle the queue
    /// head, but only the completion carries `done: true`.
    pub(crate) fn agen_yield_continue_done(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
        done: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("async generator yield continuation without a cell"));
        };
        let generator = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("yield continuation missing its generator"))?;
        if rejection {
            self.agen_settle(generator, Err(argument))?;
        } else {
            self.agen_settle(generator, Ok((argument, done)))?;
        }
        Ok(Val::undef())
    }

    /// Return completions await their value exactly like yields do — the
    /// promise-unwrap hop defers resolution behind later-attached reactions,
    /// and a rejected return value rejects the head promise rather than
    /// fulfilling with the broken promise itself (ECMA-262 §27.6.3.6).
    pub(crate) fn agen_return_settle(
        &mut self,
        generator: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator is not an object"))
            };
            let value = vm.root_native(value);
            let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
            let resolved = match vm.promise_resolve_op(intrinsic.get(vm), value.get(vm)) {
                Ok(resolved) => resolved,
                Err(Fail::Throw(reason)) => {
                    // The unwrap itself broke — a throwing constructor or then
                    // getter. Nothing may escape synchronously: the queue head
                    // rejects with the failure instead (ECMA-262 §27.6.3.9 — the
                    // completed-state clause is infallible by construction).
                    vm.agen_settle(fresh_generator(vm)?, Err(reason))?;
                    return Ok(());
                }
                Err(fail) => return Err(fail),
            };
            let resolved = vm.root_native(resolved);
            let fulfill =
                vm.native_promise_function(N_AGEN_RETURN_FULFILL, 1, fresh_generator(vm)?)?;
            let reject =
                vm.native_promise_function(N_AGEN_YIELD_REJECT, 1, fresh_generator(vm)?)?;
            let fulfill = vm.root_native(fulfill);
            let reject = vm.root_native(reject);
            let capability = vm.new_promise_capability(intrinsic.get(vm))?;
            vm.perform_promise_then(
                resolved.get(vm),
                fulfill.get(vm),
                reject.get(vm),
                capability,
            )
        })
    }

    /// `AsyncGeneratorAwaitReturn` entry: unwrap the return value and wire
    /// continuations that resume the generator with the result — fulfilled
    /// values resume as return completions, rejections and unwrap failures as
    /// throw completions (ECMA-262 §27.6.3.6).
    fn agen_await_return(
        &mut self,
        generator: Gc<'gc, JsCell>,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator is not an object"))
            };
            let value = vm.root_native(value);
            let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
            let resolved = match vm.promise_resolve_op(intrinsic.get(vm), value.get(vm)) {
                Ok(resolved) => resolved,
                Err(Fail::Throw(reason)) => {
                    // The unwrap itself broke — resume the generator with the
                    // failure as a throw completion so body-level catch clauses
                    // observe it.
                    let reason = vm.root_native(reason);
                    let depth = vm.frames.len();
                    let outcome =
                        vm.generator_drive(fresh_generator(vm)?, reason.get(vm), 1, depth, true);
                    return vm.agen_drive_outcome(fresh_generator(vm)?, outcome);
                }
                Err(fail) => return Err(fail),
            };
            let resolved = vm.root_native(resolved);
            let fulfill =
                vm.native_promise_function(N_AGEN_RETURN_DRIVE_FULFILL, 1, fresh_generator(vm)?)?;
            let reject =
                vm.native_promise_function(N_AGEN_RETURN_DRIVE_REJECT, 1, fresh_generator(vm)?)?;
            let fulfill = vm.root_native(fulfill);
            let reject = vm.root_native(reject);
            let capability = vm.new_promise_capability(intrinsic.get(vm))?;
            vm.perform_promise_then(
                resolved.get(vm),
                fulfill.get(vm),
                reject.get(vm),
                capability,
            )
        })
    }

    /// Continuation for the await-return unwrap: drive the generator with the
    /// resolved value as a return completion, or with the rejection reason as
    /// a throw completion.
    pub(crate) fn agen_await_return_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee = vm.root_native(callee);
            let argument = vm.root_native(argument);
            let Some(function) = callee.get(vm).cell else {
                return Err(host("await-return continuation without a cell"));
            };
            let generator = vm
                .scope
                .read_field(function, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("await-return continuation missing its generator"))?;
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator is not an object"))
            };
            let mode = if rejection { 1 } else { 2 };
            let depth = vm.frames.len();
            let outcome =
                vm.generator_drive(fresh_generator(vm)?, argument.get(vm), mode, depth, true);
            vm.agen_drive_outcome(fresh_generator(vm)?, outcome)?;
            Ok(Val::undef())
        })
    }

    /// `DisposeAsync` stepper: the state object carries the remaining
    /// resource entries as indexed properties plus the chain bookkeeping —
    /// `n`/`i` entry count and cursor, `pending`/`hasp` the accumulated
    /// failure, and `rp` the promise `disposeAsync` returned. Invoking one
    /// disposer per microtask hop is what gives every result its await, even
    /// when the value is null or undefined (ECMA-262 §27.4.3.5 — Dispose
    /// step 3 awaits unconditionally for the async hint).
    pub(crate) fn adisp_chain_start(
        &mut self,
        entries: &[Val<'gc>],
        result_promise: Gc<'gc, JsCell>,
    ) -> Result<(), Fail<'gc>> {
        let state = self.new_object()?;
        self.create_data_str(state, "n", Val::number(entries.len() as f64))?;
        self.create_data_str(state, "i", Val::number(0.0))?;
        self.create_data_str(state, "hasp", Val::bool(false))?;
        self.create_data_str(state, "pending", Val::undef())?;
        self.create_data_str(state, "rp", Val::from_cell(result_promise))?;
        for (index, entry) in entries.iter().enumerate() {
            self.create_data_str(state, &index.to_string(), *entry)?;
        }
        self.adisp_step_drive(state, Val::undef(), false)
    }

    /// Continuation entry shared by the fulfill and reject closures: a
    /// rejection first accumulates into the pending failure chain, then the
    /// drain advances exactly as a fulfillment would.
    pub(crate) fn adisp_step_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("disposeAsync step continuation without a cell"));
        };
        let state = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("disposeAsync step missing its state"))?;
        self.adisp_step_drive(Val::from_cell(state), argument, rejection)?;
        Ok(Val::undef())
    }

    /// One drain iteration: record a rejection if one arrived, invoke the
    /// next disposer, and either chain its result through the promise hop or
    /// settle the outcome promise when the entries run out.
    fn adisp_step_drive(
        &mut self,
        state: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<(), Fail<'gc>> {
        if rejection {
            self.adisp_chain_error(state, argument)?;
        }
        loop {
            let n_bits = self.get_str(state, "n")?;
            let count = self.to_number(n_bits)? as usize;
            let i_bits = self.get_str(state, "i")?;
            let cursor = self.to_number(i_bits)? as usize;
            if cursor >= count {
                let rp_bits = self.get_str(state, "rp")?;
                let Some(rp) = rp_bits.cell else {
                    return Err(host("disposeAsync result promise vanished"));
                };
                let hasp_bits = self.get_str(state, "hasp")?;
                let hasp = self.to_boolean(hasp_bits)?;
                if hasp {
                    let pending = self.get_str(state, "pending")?;
                    self.reject_promise(rp, pending)?;
                } else {
                    self.resolve_promise(rp, Val::undef())?;
                }
                return Ok(());
            }
            self.create_data_str(state, "i", Val::number((cursor + 1) as f64))?;
            let entry_obj = self.get_str(state, &cursor.to_string())?;
            let value = self.get_str(entry_obj, "v")?;
            let method = self.get_str(entry_obj, "m")?;
            let kind_bits = self.get_str(entry_obj, "k")?;
            let kind = self.to_number(kind_bits)? as u8;
            let result = match kind {
                0 => self.call_value(method, value, &[], CallMode::Call),
                1 => self.call_value(method, Val::undef(), &[value], CallMode::Call),
                2 => self.call_value(method, Val::undef(), &[], CallMode::Call),
                // Kind 3: a null-ish registration — nothing to call, but the
                // await hop still happens with undefined.
                _ => Ok(Val::undef()),
            };
            match result {
                Ok(produced) => {
                    // Every disposer result awaits through the promise hop —
                    // thenables flatten, primitives simply defer — and the
                    // drain resumes from the continuations (ECMA-262
                    // §27.4.3.5 Dispose step 3a).
                    let intrinsic = Val::from_cell(self.promise_ctor);
                    let resolved = match self.promise_resolve_op(intrinsic, produced) {
                        Ok(resolved) => resolved,
                        Err(Fail::Throw(reason)) => {
                            self.adisp_chain_error(state, reason)?;
                            continue;
                        }
                        Err(fail) => return Err(fail),
                    };
                    let Some(state_cell) = state.cell else {
                        return Err(host("disposeAsync state without a cell"));
                    };
                    let fulfill =
                        self.native_promise_function(N_ADISP_STEP_FULFILL, 1, state_cell)?;
                    let reject =
                        self.native_promise_function(N_ADISP_STEP_REJECT, 1, state_cell)?;
                    let capability = self.new_promise_capability(intrinsic)?;
                    self.perform_promise_then(resolved, fulfill, reject, capability)?;
                    return Ok(());
                }
                Err(Fail::Throw(reason)) => {
                    // A synchronous throw has no result to await — record it
                    // and move straight to the next entry.
                    self.adisp_chain_error(state, reason)?;
                }
                Err(fail) => return Err(fail),
            }
        }
    }

    /// Accumulate one disposal failure into the chain state: the first error
    /// passes through as-is, later ones wrap it in `SuppressedError`
    /// (ECMA-262 §27.4.3.5 — the suppressed/disposed pairing).
    fn adisp_chain_error(&mut self, state: Val<'gc>, reason: Val<'gc>) -> Result<(), Fail<'gc>> {
        let hasp_bits = self.get_str(state, "hasp")?;
        let hasp = self.to_boolean(hasp_bits)?;
        if hasp {
            let suppressed = self.get_str(state, "pending")?;
            let wrapped = self.make_suppressed_error(
                reason,
                suppressed,
                Some("An error was suppressed during disposal"),
            )?;
            self.create_data_str(state, "pending", wrapped)?;
        } else {
            self.create_data_str(state, "hasp", Val::bool(true))?;
            self.create_data_str(state, "pending", reason)?;
        }
        Ok(())
    }

    /// Shared drive-outcome handling: synchronous generator failures settle
    /// the queue head as a rejection rather than escaping the job.
    fn agen_drive_outcome(
        &mut self,
        generator: Gc<'gc, JsCell>,
        outcome: Result<(), Fail<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        if let Err(fail) = outcome {
            if matches!(fail, Fail::Throw(_)) {
                let reason = match fail {
                    Fail::Throw(reason) => reason,
                    other => return Err(other),
                };
                self.agen_settle(generator, Err(reason))?;
                return Ok(());
            }
            return Err(fail);
        }
        Ok(())
    }

    /// The queue's occupied indices straight from the elements map. The
    /// array-length scalar is not authoritative here — indexed elements are
    /// — and a BTreeMap iteration gives FIFO order for free.
    fn agen_queue_indices(&mut self, queue: Val<'gc>) -> Result<Vec<u32>, Fail<'gc>> {
        let Some(cell) = queue.cell else {
            return Ok(Vec::new());
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object
            .elements_map()
            .map(crate::cell::ElementTable::keys_vec)
            .unwrap_or_default())
    }

    fn agen_queue_push(&mut self, queue: Val<'gc>, request: Val<'gc>) -> Result<(), Fail<'gc>> {
        let next = self
            .agen_queue_indices(queue)?
            .last()
            .map(|index| index + 1)
            .unwrap_or(0);
        self.create_data_index(queue, next, request)
    }

    fn agen_queue_pop(&mut self, queue: Val<'gc>, index: u32) -> Result<(), Fail<'gc>> {
        self.delete_index(queue, index)
    }

    /// Whether the generator cell belongs to an async generator: the
    /// constructor marks it in `primitive_id` (ECMA-262 §27.6).
    pub(crate) fn is_async_generator(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
    ) -> Result<bool, Fail<'gc>> {
        let cell = self.scope.get(gen_obj).map_err(fail_gc)?;
        Ok(cell.primitive_id() == 1)
    }

    /// The pending request queue lives in the cell's spare slot as a plain
    /// array of request objects `{mode, value, resolve, reject}`.
    fn agen_queue(&mut self, gen_obj: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let existing = self
            .scope
            .read_field(gen_obj, |cell| cell.parent())
            .map_err(fail_gc)?;
        if let Some(array) = existing {
            return Ok(Val::from_cell(array));
        }
        let array = self.new_array()?;
        let Some(array_cell) = array.cell else {
            return Err(host("array allocation"));
        };
        self.scope
            .mutate_cell(gen_obj, |cell, token| {
                cell.set_parent(token.field(array_cell));
            })
            .map_err(fail_gc)?;
        Ok(array)
    }

    /// `AsyncGeneratorEnqueue` (ECMA-262 §27.6.3.2): append the completion
    /// request, drive the queue when the generator is idle, and hand back the
    /// promise immediately — execution results always arrive asynchronously.
    pub(crate) fn agen_enqueue(
        &mut self,
        this: Val<'gc>,
        argument: Val<'gc>,
        mode: u8,
        has_argument: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let this = vm.root_native(this);
            let argument = vm.root_native(argument);
            // Invalid receivers never throw synchronously — the methods return a
            // promise rejected with the TypeError so the failure surfaces through
            // the rejection handler like every other completion
            // (ECMA-262 §27.6.3.3 step 6, §27.6.3.4 step 5).
            let valid = match this.get(vm).cell {
                Some(gen_obj) => {
                    vm.kind(gen_obj)? == KIND_GENERATOR && vm.is_async_generator(gen_obj)?
                }
                None => false,
            };
            let promise_cell = vm.new_async_promise()?;
            let promise = vm.root_native(Val::from_cell(promise_cell));
            if !valid {
                let error = vm.make_error(
                    vm.type_error_proto,
                    "TypeError",
                    "Async generator method on incompatible receiver",
                )?;
                vm.reject_promise(promise_cell, error)?;
                return Ok(promise.get(vm));
            }
            let Some(gen_obj) = this.get(vm).cell else {
                return Err(host("async generator receiver vanished"));
            };
            let generator = vm.root_native(Val::from_cell(gen_obj));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator receiver vanished"))
            };
            let resolving = vm.create_resolving_functions(promise.get(vm))?;
            let request = vm.new_object()?;
            vm.create_data_str(request, "mode", Val::number(f64::from(mode)))?;
            vm.create_data_str(request, "value", argument.get(vm))?;
            vm.create_data_str(request, "hasArg", Val::bool(has_argument))?;
            vm.create_data_str(request, "promise", promise.get(vm))?;
            vm.create_data_str(request, "resolve", resolving.resolve)?;
            vm.create_data_str(request, "reject", resolving.reject)?;
            let queue = vm.agen_queue(fresh_generator(vm)?)?;
            vm.agen_queue_push(queue, request)?;
            let (_, running) = {
                let cell = vm.scope.get(fresh_generator(vm)?).map_err(fail_gc)?;
                (cell.iter_index(), cell.iter_done())
            };
            if !running {
                // The drive itself is synchronous — the generator body runs
                // through its first yield immediately so side effects order with
                // the caller's own synchronous code. Only resolution is async:
                // every yield value awaits through the promise-unwrap hop, which
                // is what queues resolution behind later-attached reactions
                // (ECMA-262 §27.6.3.7 steps 7-10).
                vm.agen_step(fresh_generator(vm)?)?;
            }
            Ok(promise.get(vm))
        })
    }

    /// `AsyncGeneratorStart` / drain driver: initiate execution for the head
    /// request when the generator is idle. Resolution never happens here —
    /// the yield, completion, and throw paths settle the head promise so
    /// await-parked execution resolves in exactly the same way.
    fn agen_step(&mut self, gen_obj: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(gen_obj));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("async generator is not an object"))
            };
            let (state, running) = {
                let cell = vm.scope.get(fresh_generator(vm)?).map_err(fail_gc)?;
                (cell.iter_index(), cell.iter_done())
            };
            if running {
                return Ok(());
            }
            let queue = vm.agen_queue(fresh_generator(vm)?)?;
            let indices = vm.agen_queue_indices(queue)?;
            let Some(&head_index) = indices.first() else {
                return Ok(());
            };
            let head = vm.get_index(queue, head_index)?;
            let mode_bits = vm.get_str(head, "mode")?;
            let mode = vm.to_number(mode_bits)? as u8;
            let value = vm.get_str(head, "value")?;
            let value = vm.root_native(value);
            let has_bits = vm.get_str(head, "hasArg")?;
            let has_argument = vm.to_boolean(has_bits)?;
            vm.scope
                .mutate_cell(fresh_generator(vm)?, |cell, _| cell.set_iter_done(true))
                .map_err(fail_gc)?;
            let depth = vm.frames.len();
            let outcome = if state == 2 {
                // A completed generator never resumes — but the completion kind
                // still shapes the settlement: return requests fulfill with the
                // value they carried, throw requests reject with it, and plain
                // nexts fulfill undefined (ECMA-262 §27.6.3.9
                // AsyncGeneratorResumeNext completed-state clauses).
                match mode {
                    1 => vm.agen_settle(fresh_generator(vm)?, Err(value.get(vm)))?,
                    2 => vm.agen_return_settle(fresh_generator(vm)?, value.get(vm))?,
                    _ => vm.agen_settle(fresh_generator(vm)?, Ok((Val::undef(), true)))?,
                }
                Ok(())
            } else if mode == 2 {
                // `AsyncGeneratorAwaitReturn`: the return value unwraps through
                // the promise machinery BEFORE the generator resumes — the
                // unwrapped value resumes as a return completion, and either an
                // unwrap failure or a later rejection resumes it as a throw, so
                // try/catch inside the body observes the failure (ECMA-262
                // §27.6.3.6). The generator stays in its running state while the
                // unwrap pends.
                vm.agen_await_return(fresh_generator(vm)?, value.get(vm))?;
                Ok(())
            } else {
                vm.generator_drive(
                    fresh_generator(vm)?,
                    value.get(vm),
                    mode,
                    depth,
                    has_argument,
                )
            };
            if let Err(fail) = outcome {
                if matches!(fail, Fail::Throw(_)) {
                    let reason = match fail {
                        Fail::Throw(reason) => reason,
                        other => return Err(other),
                    };
                    vm.agen_settle(fresh_generator(vm)?, Err(reason))?;
                    return Ok(());
                }
                return Err(fail);
            }
            Ok(())
        })
    }

    /// Shift the head request and settle its promise. `Ok((value, done))`
    /// fulfills with an iterator result; `Err(reason)` rejects. Afterwards the
    /// queue drains: a completed generator resolves every pending request with
    /// `{value: undefined, done: true}` (ECMA-262 §27.6.3.8).
    pub(crate) fn agen_settle(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        result: Result<(Val<'gc>, bool), Val<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        let queue = self.agen_queue(gen_obj)?;
        let indices = self.agen_queue_indices(queue)?;
        let Some(&head_index) = indices.first() else {
            self.scope
                .mutate_cell(gen_obj, |cell, _| cell.set_iter_done(false))
                .map_err(fail_gc)?;
            return Ok(());
        };
        let head = self.get_index(queue, head_index)?;
        self.agen_queue_pop(queue, head_index)?;
        let promise = self.get_str(head, "promise")?;
        let Some(promise_cell) = promise.cell else {
            return Err(host("async generator request missing promise"));
        };
        let completed = match result {
            Ok((value, done)) => {
                let result_obj = self.iter_result(value, done)?;
                self.fulfill_promise(promise_cell, result_obj)?;
                done
            }
            Err(reason) => {
                self.reject_promise(promise_cell, reason)?;
                true
            }
        };
        if completed {
            self.scope
                .mutate_cell(gen_obj, |cell, _| cell.set_iter_index(2))
                .map_err(fail_gc)?;
        }
        self.scope
            .mutate_cell(gen_obj, |cell, _| cell.set_iter_done(false))
            .map_err(fail_gc)?;
        if completed {
            loop {
                let queue = self.agen_queue(gen_obj)?;
                let indices = self.agen_queue_indices(queue)?;
                let Some(&next_index) = indices.first() else {
                    break;
                };
                let next = self.get_index(queue, next_index)?;
                self.agen_queue_pop(queue, next_index)?;
                let promise = self.get_str(next, "promise")?;
                let Some(promise_cell) = promise.cell else {
                    continue;
                };
                let result_obj = self.iter_result(Val::undef(), true)?;
                self.fulfill_promise(promise_cell, result_obj)?;
            }
            return Ok(());
        }
        self.agen_step(gen_obj)
    }

    /// Shared driver for `next` / `return` / `throw` (ECMA-262 §27.3.3.2–.4).
    /// `mode` is 0 next, 1 throw, 2 return. Resumption either starts the lazy
    /// frame or restores the captured continuation, then runs the body until
    /// it yields, returns, or throws across the generator boundary.
    pub(crate) fn generator_resume(
        &mut self,
        this: Val<'gc>,
        argument: Val<'gc>,
        mode: u8,
        has_argument: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(gen_obj) = this.cell else {
            return Err(self.type_error("Generator method called on an incompatible receiver"));
        };
        if self.kind(gen_obj)? != KIND_GENERATOR {
            return Err(self.type_error("Generator method called on an incompatible receiver"));
        }
        let (state, running) = {
            let cell = self.scope.get(gen_obj).map_err(fail_gc)?;
            (cell.iter_index(), cell.iter_done())
        };
        if running {
            return Err(self.type_error("Generator is already running"));
        }
        if state == 2 {
            return match mode {
                1 => Err(Fail::Throw(argument)),
                2 => self.iter_result(argument, true),
                _ => self.iter_result(Val::undef(), true),
            };
        }
        self.scope
            .mutate_cell(gen_obj, |cell, _| cell.set_iter_done(true))
            .map_err(fail_gc)?;
        let depth = self.frames.len();
        // The drive runs the body to the next yield. Loop backedges scavenge,
        // which moves the generator; the pin is the copy the safepoint updates.
        self.resume_pins.push(gen_obj);
        let pin = self.resume_pins.len() - 1;
        let outcome = self.generator_drive(gen_obj, argument, mode, depth, has_argument);
        let gen_obj = self.resume_pins[pin];
        let result = (|| -> Result<Val<'gc>, Fail<'gc>> {
            match outcome {
                Ok(()) => {
                    let (new_state, delivered) = {
                        let cell = self.scope.get(gen_obj).map_err(fail_gc)?;
                        (cell.iter_index(), cell.promise_result_imm())
                    };
                    let _ = delivered;
                    self.scope
                        .mutate_cell(gen_obj, |cell, _| cell.set_iter_done(false))
                        .map_err(fail_gc)?;
                    let value = self.generator_delivery(gen_obj)?;
                    if self.delegate_forward {
                        // A delegated result object already carries its own
                        // done/value shape — wrapping it would force the reads
                        // the delegation deliberately deferred.
                        self.delegate_forward = false;
                        if self.is_object(value)? {
                            Ok(value)
                        } else if new_state == 1 {
                            self.iter_result(value, false)
                        } else {
                            self.iter_result(value, true)
                        }
                    } else if new_state == 1 {
                        self.iter_result(value, false)
                    } else {
                        self.iter_result(value, true)
                    }
                }
                Err(fail) => {
                    self.scope
                        .mutate_cell(gen_obj, |cell, _| {
                            cell.set_iter_done(false);
                            cell.set_iter_index(2);
                        })
                        .map_err(fail_gc)?;
                    Err(fail)
                }
            }
        })();
        self.resume_pins.pop();
        result
    }

    /// `yield*` first step (ECMA-262 §14.4.4 `Evaluation of YieldDelegate`):
    /// acquire the synchronous iterator record for the operand, invoke `next`
    /// with no arguments, and either suspend with the first produced value or
    /// complete the delegation immediately when the iterator is already done.
    fn op_yield_delegate(&mut self, dst: u32, operand: Val<'gc>) -> Result<(), Fail<'gc>> {
        let generator = {
            let frame = self
                .frames
                .last()
                .ok_or_else(|| host("yield without a frame"))?;
            frame
                .generator
                .ok_or_else(|| host("yield bytecode escaped a generator frame"))?
        };
        let async_gen = self.is_async_generator(generator)?;
        let iterator = if async_gen {
            // ECMA-262 §27.6.3.6: async delegation acquires through
            // GetAsyncIterator — the asyncIterator method when present,
            // otherwise the sync iterator with results awaited per step
            // (the observable behavior of the async-from-sync wrapper for
            // forward-only iteration).
            let async_method = self.get(
                operand,
                PKey::Sym(crate::native::SYM_ASYNC_ITERATOR),
                operand,
            )?;
            if self.is_undefined(async_method) || self.is_null(async_method) {
                // Async-from-sync delegation: every value awaits through the
                // promise hop exactly like the wrapper the spec interposes.
                self.delegate_async = false;
                self.get_iterator(operand)?
            } else {
                if !self.is_callable(async_method)? {
                    return Err(self.type_error("Symbol.asyncIterator is not a function"));
                }
                let iter = self.call_value(async_method, operand, &[], CallMode::Call)?;
                if !self.is_object(iter)? {
                    return Err(self.type_error("asyncIterator result is not an object"));
                }
                // True async iterators already promise their values through
                // the result objects themselves — awaiting again would
                // observably unwrap a thenable the protocol forwards
                // verbatim.
                self.delegate_async = true;
                iter
            }
        } else {
            self.get_iterator(operand)?
        };
        let next = self.get_str(iterator, "next")?;
        if !self.is_callable(next)? {
            return Err(self.type_error("Iterator next is not a function"));
        }
        // The first `next` invocation forwards a single undefined argument —
        // the outer send value was already discarded when the generator
        // started, and the delegation enters with `received = undefined`.
        let result = self.call_value(next, iterator, &[Val::undef()], CallMode::Call)?;
        let mut value = Val::undef();
        if async_gen {
            // Async delegation awaits every inner result — the value is
            // unknown until the promise settles, so the delivery slot stays
            // undefined and the continuation fills it in. The done/value
            // reads likewise defer into the continuation.
        } else {
            if !self.is_object(result)? {
                return Err(self.type_error("Iterator result is not an object"));
            }
            let done_val = self.get_str(result, "done")?;
            let done = self.to_boolean(done_val)?;
            if done {
                // The delegation never suspends: `yield*` evaluates to the final
                // value directly and the body continues.
                value = self.get_str(result, "value")?;
                return self.write_reg(dst, value);
            }
            // Unfinished first results pass through to the consumer verbatim,
            // exactly like every later delegated step — the delivery slot
            // carries the result object itself and the forward flag tells
            // the driving `next` not to rewrap it.
            value = result;
            self.delegate_forward = true;
        }
        // Store the iterator record on the generator object. `home` carries
        // the iterator, the captured-target slot pair carries the next method,
        // and `strict` — meaningless on a generator object — is the
        // delegation-active flag.
        self.scope
            .mutate_cell(generator, |cell, token| {
                if let Some(iter_cell) = iterator.cell {
                    cell.set_home(token.field(iter_cell));
                }
                let extra = cell.extra_mut();
                if let Some(next_cell) = next.cell {
                    extra.set_captured_target(token.field(next_cell));
                    extra.set_captured_target_imm(value::heap_bits(next_cell.compressed().raw()));
                } else {
                    extra.set_captured_target(token.field_option(None));
                    extra.set_captured_target_imm(next.bits);
                }
                cell.set_strict(true);
            })
            .map_err(fail_gc)?;
        let continuation = self.capture_async_frame(dst)?;
        let frame = self
            .frames
            .last()
            .ok_or_else(|| host("yield without a frame"))?;
        let entry_envs = frame.entry_envs;
        let arg_base = frame.arg_base;
        let mark_base = frame.mark_base;
        self.scope
            .mutate_cell(generator, |cell, token| {
                cell.set_target(token.field(continuation));
                write_slot(token, cell.extra_mut().promise_result_mut(), value);
                cell.set_iter_index(1);
            })
            .map_err(fail_gc)?;
        self.envs.truncate(entry_envs);
        self.arg_stack.truncate(arg_base);
        self.marks.truncate(mark_base);
        self.frames.pop();
        if async_gen {
            // The first result routes through promise resolution like every
            // subsequent step: the continuation processes done/value and
            // either re-yields (settling the queue head) or completes the
            // delegation. Depth is the current frame count — the acquisition
            // runs inside the driving execution.
            let depth = self.frames.len();
            self.agen_delegate_route(generator, Ok(result), 0, depth)?;
        }
        Ok(())
    }

    /// Resume a suspended-delegating generator (ECMA-262 §14.4.4 the
    /// `YieldDelegate` loop). Successful inner results either re-yield — the
    /// frame is untouched and the delivery slot simply updates — or finish
    /// the delegation, restoring the frame with the final value. Throws from
    /// inner method calls inject at the suspension point so enclosing
    /// try/catch in the body observes them.
    /// `Array.fromAsync` (proposal-array-from-async): validation and input
    /// detection run synchronously, but every failure mode rejects the
    /// returned promise rather than throwing — the spec routes all input
    /// errors through the async machinery. Driving is a continuation chain:
    /// each element passes through result-settlement, value-settlement, and
    /// optional mapper-settlement natives carrying the state object.
    pub(crate) fn array_from_async(
        &mut self,
        this: Val<'gc>,
        items: Val<'gc>,
        mapfn: Val<'gc>,
        this_arg: Val<'gc>,
        mapfn_present: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        let capability = self.new_promise_capability(intrinsic)?;
        let promise = self
            .scope
            .read_field(capability, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("capability missing its promise"))?;
        let state = self.new_object()?;
        self.fa_state_write(state, "cap", Val::from_cell(capability))?;
        self.fa_state_write(state, "out", Val::undef())?;
        self.fa_state_write(state, "idx", Val::number(0.0))?;
        self.fa_state_write(state, "mapfn", mapfn)?;
        self.fa_state_write(state, "thisArg", this_arg)?;
        // Detection errors reject rather than throwing (§22.1.2.1 — the
        // entire input analysis lives inside the promise's async work).
        if mapfn_present && !self.is_undefined(mapfn) && !self.is_callable(mapfn)? {
            let fail = self.type_error("mapfn is not callable");
            if let Fail::Throw(reason) = fail {
                self.fa_settle(state, Err(reason))?;
                return Ok(Val::from_cell(promise));
            }
        }
        let detected = self.fa_detect(items, state);
        if let Err(Fail::Throw(reason)) = detected {
            self.fa_settle(state, Err(reason))?;
            return Ok(Val::from_cell(promise));
        }
        detected?;
        // §22.1.2.1: an iterator input constructs the receiver with no
        // arguments; an array-like input passes its length. The construct
        // itself can fail, which rejects rather than throws.
        let kind_raw = self.fa_state(state, "kind")?;
        let kind = self.to_number(kind_raw)?;
        let out = if self.is_constructor(this)? {
            let args = if kind == 3.0 {
                let len_raw = self.fa_state(state, "len")?;
                let len = self.to_number(len_raw)?;
                vec![Val::number(len)]
            } else {
                Vec::new()
            };
            match self.construct(this, args) {
                Ok(out) => out,
                Err(Fail::Throw(reason)) => {
                    self.fa_settle(state, Err(reason))?;
                    return Ok(Val::from_cell(promise));
                }
                Err(fail) => return Err(fail),
            }
        } else {
            if kind == 3.0 {
                let len_raw = self.fa_state(state, "len")?;
                let len = self.to_number(len_raw)?;
                if len > 4_294_967_295.0 {
                    let reason = self.range_error("Array length exceeds 2^32 - 1");
                    if let Fail::Throw(reason) = reason {
                        self.fa_settle(state, Err(reason))?;
                        return Ok(Val::from_cell(promise));
                    }
                }
            }
            self.new_array()?
        };
        self.fa_state_write(state, "out", out)?;
        // The first IteratorStep happens synchronously; later steps run from
        // the settlement continuations as microtasks.
        match self.fa_pull(state) {
            Ok(()) => {}
            Err(Fail::Throw(reason)) => {
                self.fa_close_iter(state);
                self.fa_settle(state, Err(reason))?;
            }
            Err(fail) => return Err(fail),
        }
        Ok(Val::from_cell(promise))
    }

    fn fa_state_write(
        &mut self,
        state: Val<'gc>,
        key: &str,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.create_data_property_or_throw(state, &PKey::Str(key.into()), value)
    }

    fn fa_state(&mut self, state: Val<'gc>, key: &str) -> Result<Val<'gc>, Fail<'gc>> {
        self.get_str(state, key)
    }

    /// Input analysis: async iterator method first, then sync, else the
    /// array-like length path — the spec's method-reading order.
    fn fa_detect(&mut self, items: Val<'gc>, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        if self.is_nullish(items) {
            // nullish input is treated as array-like per spec — length read
            // on undefined/null throws inside the async rejection path.
        }
        let async_method = if self.is_nullish(items) {
            Val::undef()
        } else {
            self.get(items, PKey::Sym(crate::native::SYM_ASYNC_ITERATOR), items)?
        };
        if !self.is_nullish(async_method) {
            if !self.is_callable(async_method)? {
                return Err(self.type_error("asyncIterator is not callable"));
            }
            let iter = self.call_value(async_method, items, &[], CallMode::Call)?;
            let next = self.get_str(iter, "next")?;
            self.fa_state_write(state, "kind", Val::number(1.0))?;
            self.fa_state_write(state, "iter", iter)?;
            self.fa_state_write(state, "next", next)?;
            return Ok(());
        }
        let sync_method = if self.is_nullish(items) {
            Val::undef()
        } else {
            self.get(items, PKey::Sym(crate::native::SYM_ITERATOR), items)?
        };
        if !self.is_nullish(sync_method) {
            if !self.is_callable(sync_method)? {
                return Err(self.type_error("iterator is not callable"));
            }
            let iter = self.call_value(sync_method, items, &[], CallMode::Call)?;
            let next = self.get_str(iter, "next")?;
            self.fa_state_write(state, "kind", Val::number(2.0))?;
            self.fa_state_write(state, "iter", iter)?;
            self.fa_state_write(state, "next", next)?;
            return Ok(());
        }
        let len_val = self.get_str(items, "length")?;
        let len = self.to_integer(len_val)?;
        self.fa_state_write(state, "kind", Val::number(3.0))?;
        self.fa_state_write(state, "src", items)?;
        self.fa_state_write(state, "len", Val::number(len.max(0.0)))?;
        Ok(())
    }

    /// Schedule the next driving step as a microtask continuation.
    fn fa_kick(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        let resolved = self.promise_resolve_op(intrinsic, Val::undef())?;
        let Some(state_cell) = state.cell else {
            return Err(host("fromAsync state is not an object"));
        };
        let fulfill = self.native_promise_function(crate::native::N_FA_STEP, 1, state_cell)?;
        let reject = self.native_promise_function(crate::native::N_FA_REJECT, 1, state_cell)?;
        let capability = self.new_promise_capability(intrinsic)?;
        self.perform_promise_then(resolved, fulfill, reject, capability)?;
        Ok(())
    }

    /// Settle the output promise: `Ok(value)` fulfills, `Err(reason)` rejects.
    fn fa_settle(
        &mut self,
        state: Val<'gc>,
        outcome: Result<Val<'gc>, Val<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        let cap = self.fa_state(state, "cap")?;
        let Some(cap_cell) = cap.cell else {
            return Err(host("fromAsync capability is not an object"));
        };
        let (_, resolve, reject) = self.capability_parts(cap_cell)?;
        match outcome {
            Ok(value) => {
                self.call_value(resolve, Val::undef(), &[value], CallMode::Call)?;
            }
            Err(reason) => {
                self.call_value(reject, Val::undef(), &[reason], CallMode::Call)?;
            }
        }
        Ok(())
    }

    /// Best-effort iterator close ahead of error settlement: when the input
    /// is an iterator (async or sync), mapping or reading failures must close
    /// it through IteratorClose before the rejection propagates. Close errors
    /// are swallowed — the original failure is the rejection reason.
    fn fa_close_iter(&mut self, state: Val<'gc>) {
        let kind_raw = self.fa_state(state, "kind");
        let Ok(kind_val) = kind_raw else { return };
        let Ok(kind) = self.to_number(kind_val) else {
            return;
        };
        if kind == 3.0 {
            return;
        }
        let Ok(iter) = self.fa_state(state, "iter") else {
            return;
        };
        if self.is_undefined(iter) {
            return;
        }
        let _ = self.iter_close(iter);
    }

    /// Universal rejection continuation: any promise failure anywhere in the
    /// chain rejects the output promise with the same reason.
    pub(crate) fn fa_reject(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.fa_state_of(callee)?;
        self.fa_close_iter(state);
        self.fa_settle(state, Err(reason))?;
        Ok(Val::undef())
    }

    fn fa_state_of(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("fromAsync continuation without a cell"));
        };
        let state_cell = self
            .scope
            .read_field(function, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("fromAsync continuation missing its state"))?;
        Ok(Val::from_cell(state_cell))
    }

    /// Step driver: pull the next element according to the input kind and
    /// route it through the settlement chain.
    pub(crate) fn fa_step(&mut self, callee: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.fa_state_of(callee)?;
        let outcome = self.fa_pull(state);
        match outcome {
            Err(Fail::Throw(reason)) => {
                self.fa_close_iter(state);
                self.fa_settle(state, Err(reason))?;
                return Ok(Val::undef());
            }
            Err(fail) => return Err(fail),
            Ok(pulled) => pulled,
        }
        Ok(Val::undef())
    }

    /// One pull iteration: array-like index reads and sync iterator results
    /// process inline; async iterator results chain through promise
    /// settlement. Returns nothing — settlement happens downstream.
    fn fa_pull(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        let kind_raw = self.fa_state(state, "kind")?;
        let kind = self.to_number(kind_raw)?;
        let idx_raw = self.fa_state(state, "idx")?;
        let idx = self.to_number(idx_raw)? as u64;
        if kind == 3.0 {
            let len_raw = self.fa_state(state, "len")?;
            let len = self.to_number(len_raw)? as u64;
            if idx >= len {
                self.fa_finish(state)?;
                return Ok(());
            }
            let src = self.fa_state(state, "src")?;
            let element = self.get_index(src, idx as u32)?;
            self.fa_await_value(state, element)?;
            return Ok(());
        }
        let iter = self.fa_state(state, "iter")?;
        let next = self.fa_state(state, "next")?;
        let result = self.call_value(next, iter, &[], CallMode::Call)?;
        if kind == 1.0 {
            // Async iterator: the result promise settles in a microtask.
            let intrinsic = Val::from_cell(self.promise_ctor);
            let resolved = self.promise_resolve_op(intrinsic, result)?;
            let Some(state_cell) = state.cell else {
                return Err(host("fromAsync state is not an object"));
            };
            let fulfill =
                self.native_promise_function(crate::native::N_FA_RESULT, 1, state_cell)?;
            let reject = self.native_promise_function(crate::native::N_FA_REJECT, 1, state_cell)?;
            let capability = self.new_promise_capability(intrinsic)?;
            self.perform_promise_then(resolved, fulfill, reject, capability)?;
            return Ok(());
        }
        self.fa_process_result(state, result)
    }

    /// Shared result processing for sync results and settled async results.
    fn fa_process_result(&mut self, state: Val<'gc>, result: Val<'gc>) -> Result<(), Fail<'gc>> {
        if !self.is_object(result)? {
            return Err(self.type_error("Iterator result is not an object"));
        }
        let (done, value) = self.iterator_result_pair(result)?;
        if done {
            self.fa_finish(state)?;
            return Ok(());
        }
        // An async iterator's values are already settled; only sync iterator
        // and array-like values pass through Await (proposal-array-from-async).
        let kind_raw = self.fa_state(state, "kind")?;
        let kind = self.to_number(kind_raw)?;
        if kind == 1.0 {
            self.fa_value_state(state, value)?;
            Ok(())
        } else {
            self.fa_await_value(state, value)
        }
    }

    /// Await the element value, then continue into the mapping stage.
    fn fa_await_value(&mut self, state: Val<'gc>, value: Val<'gc>) -> Result<(), Fail<'gc>> {
        let intrinsic = Val::from_cell(self.promise_ctor);
        let resolved = self.promise_resolve_op(intrinsic, value)?;
        let Some(state_cell) = state.cell else {
            return Err(host("fromAsync state is not an object"));
        };
        let fulfill = self.native_promise_function(crate::native::N_FA_VALUE, 1, state_cell)?;
        let reject = self.native_promise_function(crate::native::N_FA_REJECT, 1, state_cell)?;
        let capability = self.new_promise_capability(intrinsic)?;
        self.perform_promise_then(resolved, fulfill, reject, capability)?;
        Ok(())
    }

    /// Settled async-iterator result continuation.
    pub(crate) fn fa_result(
        &mut self,
        callee: Val<'gc>,
        result: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.fa_state_of(callee)?;
        match self.fa_process_result(state, result) {
            Err(Fail::Throw(reason)) => {
                self.fa_close_iter(state);
                self.fa_settle(state, Err(reason))?;
            }
            Err(fail) => return Err(fail),
            Ok(()) => {}
        }
        Ok(Val::undef())
    }

    /// Settled element value: apply the mapper when present, awaiting its
    /// result; otherwise the element passes through directly.
    pub(crate) fn fa_value(
        &mut self,
        callee: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.fa_state_of(callee)?;
        self.fa_value_state(state, value)
    }

    fn fa_value_state(&mut self, state: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let mapfn = self.fa_state(state, "mapfn")?;
        if self.is_undefined(mapfn) {
            return self.fa_mapped_state(state, value);
        }
        let idx_raw = self.fa_state(state, "idx")?;
        let idx = self.to_number(idx_raw)?;
        let this_arg = self.fa_state(state, "thisArg")?;
        let mapped =
            match self.call_value(mapfn, this_arg, &[value, Val::number(idx)], CallMode::Call) {
                Ok(mapped) => mapped,
                Err(Fail::Throw(reason)) => {
                    self.fa_close_iter(state);
                    self.fa_settle(state, Err(reason))?;
                    return Ok(Val::undef());
                }
                Err(fail) => return Err(fail),
            };
        let intrinsic = Val::from_cell(self.promise_ctor);
        let resolved = self.promise_resolve_op(intrinsic, mapped)?;
        let Some(state_cell) = state.cell else {
            return Err(host("fromAsync state is not an object"));
        };
        let fulfill = self.native_promise_function(crate::native::N_FA_MAPPED, 1, state_cell)?;
        let reject = self.native_promise_function(crate::native::N_FA_REJECT, 1, state_cell)?;
        let capability = self.new_promise_capability(intrinsic)?;
        self.perform_promise_then(resolved, fulfill, reject, capability)?;
        Ok(Val::undef())
    }

    /// Final per-element stage: push the value and kick the next step.
    pub(crate) fn fa_mapped(
        &mut self,
        callee: Val<'gc>,
        value: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let state = self.fa_state_of(callee)?;
        self.fa_mapped_state(state, value)
    }

    fn fa_mapped_state(&mut self, state: Val<'gc>, value: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        let out = self.fa_state(state, "out")?;
        let idx_raw = self.fa_state(state, "idx")?;
        let idx = self.to_number(idx_raw)?;
        // CreateDataPropertyOrThrow can fail on a non-configurable element
        // of a custom receiver; the iterator must close before rejection.
        let index = value::to_uint32(idx);
        match self.create_data_index(out, index, value) {
            Ok(()) => {}
            Err(Fail::Throw(reason)) => {
                self.fa_close_iter(state);
                self.fa_settle(state, Err(reason))?;
                return Ok(Val::undef());
            }
            Err(fail) => return Err(fail),
        }
        self.fa_state_write(state, "idx", Val::number(idx + 1.0))?;
        self.fa_kick(state)?;
        Ok(Val::undef())
    }

    /// Set the result length and settle the output promise.
    fn fa_finish(&mut self, state: Val<'gc>) -> Result<(), Fail<'gc>> {
        let out = self.fa_state(state, "out")?;
        let idx_raw = self.fa_state(state, "idx")?;
        let idx = self.to_number(idx_raw)?;
        let length = self.set(
            out,
            crate::exec::PKey::Str("length".into()),
            Val::number(idx),
            out,
            true,
        );
        match length {
            Ok(()) => self.fa_settle(state, Ok(out)),
            Err(Fail::Throw(reason)) => {
                self.fa_close_iter(state);
                self.fa_settle(state, Err(reason))
            }
            Err(fail) => Err(fail),
        }
    }

    /// Promise-aware delegation continuation (ECMA-262 §27.6.3.6): the
    /// awaited inner-method result arrives here. The generator rides in the
    /// continuation's target slot and the forwarding mode in `primitive_id`.
    /// Fulfillment processes the result object exactly like the synchronous
    /// delegation paths — depth zero because continuations fire in microtask
    /// checkpoints with an empty frame stack. Rejection injects at the
    /// suspension point.
    pub(crate) fn agen_delegate_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee = vm.root_native(callee);
            let argument = vm.root_native(argument);
            let Some(function) = callee.get(vm).cell else {
                return Err(host("delegation continuation without a cell"));
            };
            let generator = vm
                .scope
                .read_field(function, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("delegation continuation missing its generator"))?;
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let mode = vm.scope.get(function).map_err(fail_gc)?.primitive_id() as u8;
            if rejection {
                let outcome = vm.delegate_inject(fresh_generator(vm)?, argument.get(vm), 0);
                vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
                return Ok(Val::undef());
            }
            // Reading done/value after the await can itself throw — the abrupt
            // completion injects at the suspension point so body try/catch
            // observes it, exactly as a throw forwarded from the inner iterator
            // would (ECMA-262 §27.6.3.6).
            if !vm.is_object(argument.get(vm))? {
                let proto = vm.type_error_proto;
                let error =
                    vm.make_error(proto, "TypeError", "Iterator result is not an object")?;
                let outcome = vm.delegate_inject(fresh_generator(vm)?, error, 0);
                vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
                return Ok(Val::undef());
            }
            let reads = vm.delegate_read_pair(argument.get(vm));
            let (done, value) = match reads {
                Ok((done, value)) => (done, vm.root_native(value)),
                Err(Fail::Throw(error)) => {
                    let outcome = vm.delegate_inject(fresh_generator(vm)?, error, 0);
                    vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
                    return Ok(Val::undef());
                }
                Err(fail) => return Err(fail),
            };
            let outcome = if mode == 2 && done {
                if vm.is_async_generator(fresh_generator(vm)?)? && !vm.delegate_async {
                    // A delegated return completion awaits the inner result's
                    // value before the return completion resumes the generator
                    // (ECMA-262 §14.4.4 YieldDelegate return branch, async kind).
                    // The delegation itself is finished, so it is cleared before
                    // the awaited value resumes the frame.
                    vm.delegate_clear(fresh_generator(vm)?)?;
                    vm.agen_await_return(fresh_generator(vm)?, value.get(vm))?;
                    return Ok(Val::undef());
                }
                vm.delegate_return(fresh_generator(vm)?, value.get(vm), 0)
            } else if mode == 2 {
                // Forwarded-return with a non-done result: re-yield and stay
                // suspended in the delegation.
                let written_value = value.get(vm);
                let written = vm
                    .scope
                    .mutate_cell(fresh_generator(vm)?, |cell, token| {
                        write_slot(token, cell.extra_mut().promise_result_mut(), written_value);
                    })
                    .map_err(fail_gc);
                match written {
                    Ok(()) => {
                        if vm.delegate_async {
                            vm.agen_settle(fresh_generator(vm)?, Ok((value.get(vm), false)))
                        } else {
                            // `return` forwarded through the async-from-sync
                            // wrapper never closes on a rejected value promise
                            // (`closeOnRejection` is false for `return`).
                            vm.agen_delegate_yield_settle(
                                fresh_generator(vm)?,
                                value.get(vm),
                                false,
                            )
                        }
                    }
                    Err(fail) => Err(fail),
                }
            } else {
                vm.delegate_result_core(fresh_generator(vm)?, done, value.get(vm), 0, true)
            };
            vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
            Ok(Val::undef())
        })
    }

    /// Await a delegated value exactly like [`Self::agen_yield_settle`], but
    /// close the sync iterator when the value promise rejects. `yield*` over a
    /// sync iterable goes through the async-from-sync wrapper, whose
    /// `next`/`throw` continuations close the sync iterator on an unfinished
    /// rejected value (`closeOnRejection` in ECMA-262 §27.1.4.4); this engine
    /// inlines the wrapper, so the delegation end has to reproduce it.
    fn agen_delegate_yield_settle(
        &mut self,
        generator: Gc<'gc, JsCell>,
        value: Val<'gc>,
        close_on_rejection: bool,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let value = vm.root_native(value);
            let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
            let resolved = match vm.promise_resolve_op(intrinsic.get(vm), value.get(vm)) {
                Ok(resolved) => resolved,
                Err(Fail::Throw(reason)) => {
                    let reason = vm.root_native(reason);
                    let reason = if close_on_rejection {
                        let closed =
                            vm.agen_delegate_close(fresh_generator(vm)?, reason.get(vm))?;
                        vm.root_native(closed)
                    } else {
                        reason
                    };
                    vm.agen_settle(fresh_generator(vm)?, Err(reason.get(vm)))?;
                    return Ok(());
                }
                Err(fail) => return Err(fail),
            };
            let resolved = vm.root_native(resolved);
            let fulfill =
                vm.native_promise_function(N_AGEN_YIELD_FULFILL, 1, fresh_generator(vm)?)?;
            let reject = vm.native_promise_function(
                crate::native::N_AGEN_DELEGATE_YIELD_REJECT,
                1,
                fresh_generator(vm)?,
            )?;
            if let Some(cell) = reject.cell {
                vm.scope
                    .mutate_cell(cell, |object, _| {
                        object.set_primitive_id(u32::from(close_on_rejection));
                    })
                    .map_err(fail_gc)?;
            }
            let fulfill = vm.root_native(fulfill);
            let reject = vm.root_native(reject);
            let capability = vm.new_promise_capability(intrinsic.get(vm))?;
            vm.perform_promise_then(
                resolved.get(vm),
                fulfill.get(vm),
                reject.get(vm),
                capability,
            )
        })
    }

    /// Close the sync iterator a suspended delegation is iterating, letting
    /// the close's own abrupt completion replace `reason` (ECMA-262 §7.4.6).
    fn agen_delegate_close(
        &mut self,
        generator: Gc<'gc, JsCell>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(generator));
            let reason = vm.root_native(reason);
            let generator_cell = generator
                .get(vm)
                .cell
                .ok_or_else(|| host("delegated generator is not an object"))?;
            let iterator = vm
                .scope
                .read_field(generator_cell, |cell| cell.home())
                .map_err(fail_gc)?;
            let Some(iterator) = iterator else {
                return Ok(reason.get(vm));
            };
            vm.afs_close_throw(Val::from_cell(iterator), reason.get(vm))
        })
    }

    /// Rejection continuation for a delegated value promise: close the sync
    /// iterator when the completion calls for it, then reject the queue head.
    pub(crate) fn agen_delegate_yield_reject(
        &mut self,
        callee: Val<'gc>,
        reason: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee = vm.root_native(callee);
            let reason = vm.root_native(reason);
            let Some(function) = callee.get(vm).cell else {
                return Err(host("delegated yield rejection without a cell"));
            };
            let generator = vm
                .scope
                .read_field(function, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("delegated yield rejection missing its generator"))?;
            let generator = vm.root_native(Val::from_cell(generator));
            let close = vm.scope.get(function).map_err(fail_gc)?.primitive_id() != 0;
            let reason = if close {
                let generator_cell = generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))?;
                let closed = vm.agen_delegate_close(generator_cell, reason.get(vm))?;
                vm.root_native(closed)
            } else {
                reason
            };
            let generator_cell = generator
                .get(vm)
                .cell
                .ok_or_else(|| host("delegated generator is not an object"))?;
            vm.agen_settle(generator_cell, Err(reason.get(vm)))?;
            Ok(Val::undef())
        })
    }

    /// Continuation for the awaited `return`-completion value of async
    /// delegation with no inner `return` method (ECMA-262 §15.5.5 YieldDelegate
    /// step c.iii): fulfillment propagates the return completion, rejection
    /// injects the reason at the `yield*` point so body `catch` clauses observe
    /// it. The generator rides in the callee's target slot.
    pub(crate) fn agen_delegate_return_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee = vm.root_native(callee);
            let argument = vm.root_native(argument);
            let Some(function) = callee.get(vm).cell else {
                return Err(host("delegation return continuation without a cell"));
            };
            let generator = vm
                .scope
                .read_field(function, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("delegation return continuation missing its generator"))?;
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let outcome = if rejection {
                vm.delegate_inject(fresh_generator(vm)?, argument.get(vm), 0)
            } else {
                vm.delegate_return(fresh_generator(vm)?, argument.get(vm), 0)
            };
            vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
            Ok(Val::undef())
        })
    }

    /// Continuation for the awaited close result of the `yield*` throw path.
    /// `AsyncIteratorClose` with a *normal* completion (the pre-close
    /// completion of the missing-`throw` branch) propagates an abrupt close
    /// as the injected error, and only a clean close raises the mandated
    /// fresh TypeError (ECMA-262 §14.4.4 YieldDelegate step b.ii with
    /// §7.4.13).
    pub(crate) fn agen_throw_close_continue(
        &mut self,
        callee: Val<'gc>,
        argument: Val<'gc>,
        rejection: bool,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let callee = vm.root_native(callee);
            let argument = vm.root_native(argument);
            let Some(function) = callee.get(vm).cell else {
                return Err(host("throw-close continuation without a cell"));
            };
            let generator = vm
                .scope
                .read_field(function, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("throw-close continuation missing its generator"))?;
            let generator = vm.root_native(Val::from_cell(generator));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let error = if rejection {
                argument.get(vm)
            } else {
                let proto = vm.type_error_proto;
                vm.make_error(
                    proto,
                    "TypeError",
                    "The iterator does not provide a 'throw' method",
                )?
            };
            let outcome = vm.delegate_inject(fresh_generator(vm)?, error, 0);
            vm.agen_delegate_settle_escape(fresh_generator(vm)?, outcome)?;
            Ok(Val::undef())
        })
    }

    /// Read the done/value pair off an iterator result exactly once.
    fn delegate_read_pair(&mut self, result: Val<'gc>) -> Result<(bool, Val<'gc>), Fail<'gc>> {
        let done_val = self.get_str(result, "done")?;
        let done = self.to_boolean(done_val)?;
        let value = self.get_str(result, "value")?;
        Ok((done, value))
    }

    /// A throw escaping delegation processing means the generator completed
    /// abruptly: the queue head rejects with the reason, mirroring the drive
    /// entry's outcome handling for ordinary bodies.
    fn agen_delegate_settle_escape(
        &mut self,
        generator: Gc<'gc, JsCell>,
        outcome: Result<(), Fail<'gc>>,
    ) -> Result<(), Fail<'gc>> {
        match outcome {
            Ok(()) => Ok(()),
            Err(Fail::Throw(reason)) => self.agen_settle(generator, Err(reason)),
            Err(fail) => Err(fail),
        }
    }

    /// Route an inner-method result through promise resolution for async
    /// delegation: every result — promise or plain object — settles in a
    /// microtask, matching the spec's unconditional await. A synchronous
    /// throw from the method call itself injects immediately at the
    /// suspension point. The continuation carries the forwarding mode so
    /// return-completion keeps its distinct endgame.
    fn agen_delegate_route(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        outcome: Result<Val<'gc>, Fail<'gc>>,
        mode: u8,
        depth: usize,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(gen_obj));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let result = match outcome {
                Ok(result) => result,
                Err(Fail::Throw(error)) => {
                    return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                }
                Err(fail) => return Err(fail),
            };
            let result = vm.root_native(result);
            let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
            let resolved = vm.promise_resolve_op(intrinsic.get(vm), result.get(vm))?;
            let resolved = vm.root_native(resolved);
            let fulfill = vm.native_promise_function(
                crate::native::N_AGEN_DELEGATE_FULFILL,
                1,
                fresh_generator(vm)?,
            )?;
            let reject = vm.native_promise_function(
                crate::native::N_AGEN_DELEGATE_REJECT,
                1,
                fresh_generator(vm)?,
            )?;
            for function in [fulfill, reject] {
                if let Some(cell) = function.cell {
                    vm.scope
                        .mutate_cell(cell, |c, _| c.set_primitive_id(u32::from(mode)))
                        .map_err(fail_gc)?;
                }
            }
            let fulfill = vm.root_native(fulfill);
            let reject = vm.root_native(reject);
            let capability = vm.new_promise_capability(intrinsic.get(vm))?;
            vm.perform_promise_then(
                resolved.get(vm),
                fulfill.get(vm),
                reject.get(vm),
                capability,
            )?;
            Ok(())
        })
    }

    /// Async-generator half of delegated resumption. Every value that crosses
    /// an inner method, getter, or promise-resolution hook is pinned because
    /// those operations can reach a moving safepoint before the continuation
    /// is installed.
    fn generator_drive_delegated_async(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        argument: Val<'gc>,
        mode: u8,
        depth: usize,
        has_argument: bool,
        iterator: Val<'gc>,
        next: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        self.with_native_roots(|vm| {
            let generator = vm.root_native(Val::from_cell(gen_obj));
            let fresh_generator = |vm: &Interp<'gc>| {
                generator
                    .get(vm)
                    .cell
                    .ok_or_else(|| host("delegated generator is not an object"))
            };
            let argument = vm.root_native(argument);
            let iterator = vm.root_native(iterator);
            let next = vm.root_native(next);
            // Async delegation: inner-method results are always awaited, so
            // every outcome routes through promise resolution and the drive
            // returns unsettled — the continuation settles the queue head
            // when the inner promise resolves (ECMA-262 §27.6.3.6).
            let outcome = match mode {
                0 => {
                    let argument_value = argument.get(vm);
                    let argv = if has_argument {
                        std::slice::from_ref(&argument_value)
                    } else {
                        &[]
                    };
                    vm.call_value(next.get(vm), iterator.get(vm), argv, CallMode::Call)
                }
                1 => {
                    let throw_method = match vm.get_str(iterator.get(vm), "throw") {
                        Ok(method) => method,
                        Err(Fail::Throw(error)) => {
                            return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                        }
                        Err(fail) => return Err(fail),
                    };
                    if vm.is_callable(throw_method)? {
                        vm.call_value(
                            throw_method,
                            iterator.get(vm),
                            &[argument.get(vm)],
                            CallMode::Call,
                        )
                    } else {
                        // No inner `throw`: AsyncIteratorClose with a normal
                        // completion runs first so the iterator can clean up.
                        // An abrupt close replaces the mandated fresh
                        // TypeError; only a clean close raises it
                        // (ECMA-262 §14.4.4 YieldDelegate step b.ii with
                        // §7.4.13 AsyncIteratorClose).
                        let return_method = match vm.get_str(iterator.get(vm), "return") {
                            Ok(method) => method,
                            Err(Fail::Throw(error)) => {
                                return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                            }
                            Err(fail) => return Err(fail),
                        };
                        if vm.is_nullish(return_method) {
                            let proto = vm.type_error_proto;
                            let error = vm.make_error(
                                proto,
                                "TypeError",
                                "The iterator does not provide a 'throw' method",
                            )?;
                            return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                        }
                        if !vm.is_callable(return_method)? {
                            let error =
                                match vm.type_error("iterator return method is not callable") {
                                    Fail::Throw(error) => error,
                                    fail => return Err(fail),
                                };
                            return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                        }
                        match vm.call_value(return_method, iterator.get(vm), &[], CallMode::Call) {
                            Ok(value) => {
                                let value = vm.root_native(value);
                                let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
                                match vm.promise_resolve_op(intrinsic.get(vm), value.get(vm)) {
                                    Ok(resolved) => {
                                        let resolved = vm.root_native(resolved);
                                        let fulfill = vm.native_promise_function(
                                            crate::native::N_AGEN_THROW_CLOSE_FULFILL,
                                            1,
                                            fresh_generator(vm)?,
                                        )?;
                                        let reject = vm.native_promise_function(
                                            crate::native::N_AGEN_THROW_CLOSE_REJECT,
                                            1,
                                            fresh_generator(vm)?,
                                        )?;
                                        let fulfill = vm.root_native(fulfill);
                                        let reject = vm.root_native(reject);
                                        let capability =
                                            vm.new_promise_capability(intrinsic.get(vm))?;
                                        return vm.perform_promise_then(
                                            resolved.get(vm),
                                            fulfill.get(vm),
                                            reject.get(vm),
                                            capability,
                                        );
                                    }
                                    Err(Fail::Throw(error)) => {
                                        return vm.delegate_inject(
                                            fresh_generator(vm)?,
                                            error,
                                            depth,
                                        );
                                    }
                                    Err(fail) => return Err(fail),
                                }
                            }
                            Err(Fail::Throw(error)) => {
                                return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                            }
                            Err(fail) => return Err(fail),
                        }
                    }
                }
                _ => {
                    let return_method = match vm.get_str(iterator.get(vm), "return") {
                        Ok(method) => method,
                        Err(Fail::Throw(error)) => {
                            return vm.delegate_inject(fresh_generator(vm)?, error, depth);
                        }
                        Err(fail) => return Err(fail),
                    };
                    if vm.is_callable(return_method)? {
                        vm.call_value(
                            return_method,
                            iterator.get(vm),
                            &[argument.get(vm)],
                            CallMode::Call,
                        )
                    } else {
                        // ECMA-262 §15.5.5 YieldDelegate step c.iii: with no
                        // inner `return`, the received value is awaited once
                        // before the return completion propagates.
                        let intrinsic = vm.root_native(Val::from_cell(vm.promise_ctor));
                        let resolved =
                            match vm.promise_resolve_op(intrinsic.get(vm), argument.get(vm)) {
                                Ok(resolved) => resolved,
                                Err(Fail::Throw(reason)) => {
                                    return vm.delegate_inject(fresh_generator(vm)?, reason, depth);
                                }
                                Err(fail) => return Err(fail),
                            };
                        let resolved = vm.root_native(resolved);
                        let fulfill = vm.native_promise_function(
                            crate::native::N_AGEN_DELEGATE_RETURN_FULFILL,
                            1,
                            fresh_generator(vm)?,
                        )?;
                        let reject = vm.native_promise_function(
                            crate::native::N_AGEN_DELEGATE_RETURN_REJECT,
                            1,
                            fresh_generator(vm)?,
                        )?;
                        let fulfill = vm.root_native(fulfill);
                        let reject = vm.root_native(reject);
                        let capability = vm.new_promise_capability(intrinsic.get(vm))?;
                        return vm.perform_promise_then(
                            resolved.get(vm),
                            fulfill.get(vm),
                            reject.get(vm),
                            capability,
                        );
                    }
                }
            };
            vm.agen_delegate_route(fresh_generator(vm)?, outcome, mode, depth)
        })
    }

    fn generator_drive_delegated(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        argument: Val<'gc>,
        mode: u8,
        depth: usize,
        has_argument: bool,
    ) -> Result<(), Fail<'gc>> {
        let (iterator, next) = {
            let cell = self.scope.get(gen_obj).map_err(fail_gc)?;
            let iter = cell.home().raw().raw();
            (
                iter,
                (
                    cell.captured_target_imm(),
                    cell.captured_target_field().raw().raw(),
                ),
            )
        };
        let iterator = self.value_from_parts(0, iterator)?;
        let next = self.value_from_parts(next.0, next.1)?;
        if self.is_async_generator(gen_obj)? {
            return self.generator_drive_delegated_async(
                gen_obj,
                argument,
                mode,
                depth,
                has_argument,
                iterator,
                next,
            );
        }

        match mode {
            0 => {
                // Forward the sent value to the inner `next`, preserving the
                // resumption arity: a `next()` with no arguments forwards no
                // arguments rather than an explicit undefined (ECMA-262
                // §27.5.1.2 — the delegated call mirrors the receiver's own
                // argument list).
                let argv = if has_argument {
                    std::slice::from_ref(&argument)
                } else {
                    &[]
                };
                match self.call_value(next, iterator, argv, CallMode::Call) {
                    Ok(result) => self.delegate_result(gen_obj, result, depth),
                    Err(Fail::Throw(error)) => self.delegate_inject(gen_obj, error, depth),
                    Err(fail) => Err(fail),
                }
            }
            1 => {
                // Forward to inner `throw` when it exists; otherwise close the
                // iterator and inject the exception at the suspension point.
                let throw_method = match self.get_str(iterator, "throw") {
                    Ok(method) => method,
                    Err(Fail::Throw(error)) => {
                        return self.delegate_inject(gen_obj, error, depth);
                    }
                    Err(fail) => return Err(fail),
                };
                if self.is_callable(throw_method)? {
                    match self.call_value(throw_method, iterator, &[argument], CallMode::Call) {
                        Ok(result) => self.delegate_result(gen_obj, result, depth),
                        Err(Fail::Throw(error)) => self.delegate_inject(gen_obj, error, depth),
                        Err(fail) => Err(fail),
                    }
                } else {
                    // No inner `throw`: close the iterator, then inject a fresh
                    // TypeError at the suspension point — the original thrown
                    // value is discarded entirely (YieldDelegate step 5.b.iii).
                    match self.iter_close(iterator) {
                        Ok(()) => {
                            let proto = self.type_error_proto;
                            let error = self.make_error(
                                proto,
                                "TypeError",
                                "The iterator does not provide a 'throw' method",
                            )?;
                            self.delegate_inject(gen_obj, error, depth)
                        }
                        Err(Fail::Throw(error)) => self.delegate_inject(gen_obj, error, depth),
                        Err(fail) => Err(fail),
                    }
                }
            }
            _ => {
                // `return` completion: forward to inner `return` when present.
                let return_method = match self.get_str(iterator, "return") {
                    Ok(method) => method,
                    Err(Fail::Throw(error)) => {
                        return self.delegate_inject(gen_obj, error, depth);
                    }
                    Err(fail) => return Err(fail),
                };
                if self.is_callable(return_method)? {
                    match self.call_value(return_method, iterator, &[argument], CallMode::Call) {
                        Ok(result) => {
                            if !self.is_object(result)? {
                                let proto = self.type_error_proto;
                                let error = self.make_error(
                                    proto,
                                    "TypeError",
                                    "Iterator result is not an object",
                                )?;
                                return self.delegate_inject(gen_obj, error, depth);
                            }
                            // The return-delegation reads run user getters —
                            // abrupt completions inject into the generator at
                            // the yield* point exactly like the next/throw
                            // paths (ECMA-262 §27.5.1.2).
                            let done_val = match self.get_str(result, "done") {
                                Ok(done_val) => done_val,
                                Err(Fail::Throw(error)) => {
                                    return self.delegate_inject(gen_obj, error, depth);
                                }
                                Err(fail) => return Err(fail),
                            };
                            let done = self.to_boolean(done_val)?;
                            if done {
                                // Only a completing result reads `value` —
                                // unfinished ones forward to the consumer
                                // verbatim so user getters fire strictly on
                                // demand (ECMA-262 §27.5.1.2 forwarding note).
                                let value = match self.get_str(result, "value") {
                                    Ok(value) => value,
                                    Err(Fail::Throw(error)) => {
                                        return self.delegate_inject(gen_obj, error, depth);
                                    }
                                    Err(fail) => return Err(fail),
                                };
                                self.delegate_return(gen_obj, value, depth)
                            } else if self.is_async_generator(gen_obj)? {
                                let value = match self.get_str(result, "value") {
                                    Ok(value) => value,
                                    Err(Fail::Throw(error)) => {
                                        return self.delegate_inject(gen_obj, error, depth);
                                    }
                                    Err(fail) => return Err(fail),
                                };
                                self.scope
                                    .mutate_cell(gen_obj, |cell, token| {
                                        write_slot(
                                            token,
                                            cell.extra_mut().promise_result_mut(),
                                            value,
                                        );
                                    })
                                    .map_err(fail_gc)?;
                                if self.delegate_async {
                                    // True async iterators forward values
                                    // verbatim — the protocol already
                                    // promises them, so the queue head
                                    // settles without the unwrap hop.
                                    self.agen_settle(gen_obj, Ok((value, false)))?;
                                } else {
                                    // Async-from-sync delegates await the
                                    // value eagerly — the continuation
                                    // resolves the queue head once it unwraps.
                                    self.agen_yield_settle(gen_obj, value)?;
                                }
                                Ok(())
                            } else {
                                // Sync forwarding: the result object passes to
                                // the consumer verbatim — no `value` read at
                                // all until the consumer asks for it.
                                self.scope
                                    .mutate_cell(gen_obj, |cell, token| {
                                        write_slot(
                                            token,
                                            cell.extra_mut().promise_result_mut(),
                                            result,
                                        );
                                    })
                                    .map_err(fail_gc)?;
                                self.delegate_forward = true;
                                Ok(())
                            }
                        }
                        Err(Fail::Throw(error)) => self.delegate_inject(gen_obj, error, depth),
                        Err(fail) => Err(fail),
                    }
                } else {
                    self.delegate_return(gen_obj, argument, depth)
                }
            }
        }
    }

    /// Shared result handling for delegated next/throw forwarding: a finished
    /// iterator completes the delegation into the resume register, an
    /// unfinished one re-yields without touching the frame.
    fn delegate_result(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        result: Val<'gc>,
        depth: usize,
    ) -> Result<(), Fail<'gc>> {
        if !self.is_object(result)? {
            let proto = self.type_error_proto;
            let error = self.make_error(proto, "TypeError", "Iterator result is not an object")?;
            return self.delegate_inject(gen_obj, error, depth);
        }
        // Reading the result object's properties runs user code — getters
        // may throw, and that abrupt completion belongs INSIDE the generator
        // as a throw at the yield* point, not escaping the drive machinery
        // (ECMA-262 §27.5.1.2 GetIteratorResult abrupt propagation).
        let done_val = match self.get_str(result, "done") {
            Ok(done_val) => done_val,
            Err(Fail::Throw(error)) => return self.delegate_inject(gen_obj, error, depth),
            Err(fail) => return Err(fail),
        };
        let done = self.to_boolean(done_val)?;
        // ECMA-262 §14.4.4 YieldDelegate: an unfinished result passes to the
        // consumer verbatim — reading `value` here would fire user getters
        // before the consumer ever asks, so sync generators forward the
        // object itself and skip the read entirely. Async generators keep
        // the eager read: their continuation awaits the unwrapped value.
        if !done && !self.is_async_generator(gen_obj)? {
            self.scope
                .mutate_cell(gen_obj, |cell, token| {
                    write_slot(token, cell.extra_mut().promise_result_mut(), result);
                })
                .map_err(fail_gc)?;
            self.delegate_forward = true;
            return Ok(());
        }
        let value = match self.get_str(result, "value") {
            Ok(value) => value,
            Err(Fail::Throw(error)) => return self.delegate_inject(gen_obj, error, depth),
            Err(fail) => return Err(fail),
        };
        self.delegate_result_core(gen_obj, done, value, depth, false)
    }

    /// Post-read delegation result handling shared by the synchronous drive
    /// and the promise-aware continuation: done completes the delegation into
    /// the resume register, unfinished re-yields and settles the queue head
    /// for async generators.
    fn delegate_result_core(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        done: bool,
        value: Val<'gc>,
        depth: usize,
        close_on_rejection: bool,
    ) -> Result<(), Fail<'gc>> {
        if done {
            // Delegation complete: restore the frame with the final value in
            // the yield* destination register.
            self.delegate_clear(gen_obj)?;
            let continuation = self
                .scope
                .read_field(gen_obj, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("suspended generator missing its continuation"))?;
            let values = self.continuation_values(continuation)?;
            let (_depth, resume_dst) = self.restore_async_frame(&values)?;
            if resume_dst != NO_DST {
                self.write_reg(resume_dst, value)?;
            }
            self.run_until(depth)
        } else {
            self.scope
                .mutate_cell(gen_obj, |cell, token| {
                    write_slot(token, cell.extra_mut().promise_result_mut(), value);
                })
                .map_err(fail_gc)?;
            if self.is_async_generator(gen_obj)? {
                if self.delegate_async {
                    // True async iterators forward values verbatim — the
                    // protocol already promises them through the result
                    // objects, so the queue head settles without unwrapping.
                    self.agen_settle(gen_obj, Ok((value, false)))?;
                } else {
                    self.agen_delegate_yield_settle(gen_obj, value, close_on_rejection)?;
                }
            }
            Ok(())
        }
    }

    /// Inject an exception at the delegation suspension point: restore the
    /// frame and raise so internal try/catch observes it.
    fn delegate_inject(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        error: Val<'gc>,
        depth: usize,
    ) -> Result<(), Fail<'gc>> {
        self.delegate_clear(gen_obj)?;
        let continuation = self
            .scope
            .read_field(gen_obj, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("suspended generator missing its continuation"))?;
        let values = self.continuation_values(continuation)?;
        self.restore_async_frame(&values)?;
        self.exception = Some(error);
        self.raise_within(depth)?;
        self.run_until(depth)
    }

    /// Complete the generator with a return completion at the suspension
    /// point, running enclosing finally chains through the ordinary
    /// return-completion machinery.
    fn delegate_return(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        value: Val<'gc>,
        depth: usize,
    ) -> Result<(), Fail<'gc>> {
        self.delegate_clear(gen_obj)?;
        let continuation = self
            .scope
            .read_field(gen_obj, |cell| cell.target())
            .map_err(fail_gc)?
            .ok_or_else(|| host("suspended generator missing its continuation"))?;
        let values = self.continuation_values(continuation)?;
        self.restore_async_frame(&values)?;
        self.do_return(value)?;
        self.run_until(depth)
    }

    fn delegate_clear(&mut self, gen_obj: Gc<'gc, JsCell>) -> Result<(), Fail<'gc>> {
        self.scope
            .mutate_cell(gen_obj, |cell, token| {
                cell.set_strict(false);
                cell.set_home(token.field_option(None));
                if let Some(extra) = cell.allocated_extra_mut() {
                    extra.set_captured_target(token.field_option(None));
                    extra.set_captured_target_imm(value::undef());
                }
            })
            .map_err(fail_gc)?;
        Ok(())
    }

    /// Raise the pending exception with the throw floor pinned at `depth`:
    /// unwinding may cross generator-internal frames but never the resumer's
    /// activation — an exception uncaught inside the generator surfaces as
    /// the resume call's own throw completion, which the resumer's ordinary
    /// error handling then observes (ECMA-262 §27.3.3.3).
    fn raise_within(&mut self, depth: usize) -> Result<(), Fail<'gc>> {
        let saved = self.throw_floor;
        self.throw_floor = depth;
        let raised = self.raise();
        self.throw_floor = saved;
        raised
    }

    fn generator_drive(
        &mut self,
        gen_obj: Gc<'gc, JsCell>,
        argument: Val<'gc>,
        mode: u8,
        depth: usize,
        has_argument: bool,
    ) -> Result<(), Fail<'gc>> {
        {
            let delegating = self.scope.get(gen_obj).map_err(fail_gc)?.strict();
            if delegating {
                return self.generator_drive_delegated(
                    gen_obj,
                    argument,
                    mode,
                    depth,
                    has_argument,
                );
            }
            // Suspended: restore the captured continuation.
            let continuation = self
                .scope
                .read_field(gen_obj, |cell| cell.target())
                .map_err(fail_gc)?
                .ok_or_else(|| host("suspended generator missing its continuation"))?;
            let values = self.continuation_values(continuation)?;
            let (_depth, resume_dst) = self.restore_async_frame(&values)?;
            if let Some(frame) = self.frames.last_mut() {
                frame.generator = Some(gen_obj);
            }
            match mode {
                1 => {
                    self.exception = Some(argument);
                    self.raise_within(depth)?;
                }
                2 => {
                    // `return` completion at the suspension point: route through
                    // the ordinary return-completion machinery so enclosing
                    // finally blocks execute before the boundary completes the
                    // generator (ECMA-262 §27.3.3.4).
                    self.do_return(argument)?;
                    return self.run_until(depth);
                }
                _ => {
                    // NO_DST means the capture happened at the body-start
                    // boundary: the first `next` argument is discarded because
                    // no yield is waiting (ECMA-262 §27.3.3.2).
                    if resume_dst != NO_DST {
                        self.write_reg(resume_dst, argument)?;
                    }
                }
            }
        }
        self.run_until(depth)
    }

    /// Read the delivery slot, clearing it so a misbehaving resumer cannot
    /// observe a stale value.
    fn generator_delivery(&mut self, gen_obj: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let cell = self.scope.get(gen_obj).map_err(fail_gc)?;
            (
                cell.promise_result_imm(),
                cell.promise_result_field().raw().raw(),
            )
        };
        let value = self.value_from_parts(imm, raw)?;
        self.scope
            .mutate_cell(gen_obj, |cell, token| {
                write_slot(token, cell.extra_mut().promise_result_mut(), Val::undef());
            })
            .map_err(fail_gc)?;
        Ok(value)
    }
}
