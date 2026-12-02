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

use ae_gc::Gc;
use ae_gc::cage::CompressedPtr;

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, Microtask, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_FUNCTION, KIND_PROMISE, KIND_PROMISE_CAPABILITY, KIND_PROMISE_COMBINATOR,
    KIND_PROMISE_ELEMENT, KIND_PROMISE_RESOLVING, PromiseReaction, Slot,
};
use crate::native::{
    N_PROMISE_ALL_ELEMENT, N_PROMISE_ANY_ELEMENT, N_PROMISE_CAPABILITY_EXECUTOR,
    N_PROMISE_FINALLY_CATCH, N_PROMISE_FINALLY_THEN, N_PROMISE_REASON_THROWER,
    N_PROMISE_REJECT_FUNCTION, N_PROMISE_RESOLVE_FUNCTION, N_PROMISE_SETTLED_FULFILL_ELEMENT,
    N_PROMISE_SETTLED_REJECT_ELEMENT, N_PROMISE_VALUE_THUNK, SYM_SPECIES,
};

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
        let promise = self.new_promise_object(new_target)?;
        let resolving = self.create_resolving_functions(promise)?;
        let completion = self.call_value(
            executor,
            Val::undef(),
            &[resolving.resolve, resolving.reject],
            CallMode::Call,
        );
        match completion {
            Ok(_) => {}
            Err(Fail::Throw(reason)) => {
                self.call_value(resolving.reject, Val::undef(), &[reason], CallMode::Call)?;
            }
            Err(fail @ Fail::Host(_)) => return Err(fail),
        }
        Ok(promise)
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
        if self.is_promise(value)? {
            let value_constructor = self.get_str(value, "constructor")?;
            if self.strict_eq(value_constructor, constructor)? {
                return Ok(value);
            }
        }
        let capability = self.new_promise_capability(constructor)?;
        let (promise, resolve, _) = self.capability_parts(capability)?;
        self.call_value(resolve, Val::undef(), &[value], CallMode::Call)?;
        Ok(promise)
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
            .read_field(function, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise capability executor missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind != KIND_PROMISE_CAPABILITY {
            return Err(host(
                "promise capability executor target is not a capability",
            ));
        }
        let (resolve_imm, resolve_raw, reject_imm, reject_raw) = {
            let cell = self.scope.get(record).map_err(fail_gc)?;
            (
                cell.capability_resolve.imm,
                cell.capability_resolve.edge.raw().raw(),
                cell.capability_reject.imm,
                cell.capability_reject.edge.raw().raw(),
            )
        };
        let existing_resolve = self.value_from_parts(resolve_imm, resolve_raw)?;
        let existing_reject = self.value_from_parts(reject_imm, reject_raw)?;
        if !self.is_undefined(existing_resolve) || !self.is_undefined(existing_reject) {
            return Err(self.type_error("Promise resolving functions were captured twice"));
        }
        self.scope
            .mutate_cell(record, |cell, token| {
                write_slot(token, &mut cell.capability_resolve, resolve);
                write_slot(token, &mut cell.capability_reject, reject);
            })
            .map_err(fail_gc)?;
        Ok(Val::undef())
    }

    /// The promise brand check (ECMA-262 §27.2.1.6 `IsPromise`).
    pub(crate) fn is_promise(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        Ok(self.scope.get(cell).map_err(fail_gc)?.kind == KIND_PROMISE)
    }

    /// Drain the realm promise-job queue in FIFO order. Jobs enqueueing more jobs
    /// are processed by the same checkpoint, as required for a microtask checkpoint.
    pub(super) fn drain_microtasks(&mut self) -> Result<(), Fail<'gc>> {
        while let Some(job) = self.microtasks.pop_front() {
            self.run_microtask(job)?;
        }
        Ok(())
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
        let (failed, outcome) = if self.is_undefined(handler) {
            (rejection, argument)
        } else {
            match self.call_value(handler, Val::undef(), &[argument], CallMode::Call) {
                Ok(value) => (false, value),
                Err(Fail::Throw(reason)) => (true, reason),
                Err(fail @ Fail::Host(_)) => return Err(fail),
            }
        };
        let (_, resolve, reject) = self.capability_parts(capability)?;
        if failed {
            self.call_value(reject, Val::undef(), &[outcome], CallMode::Call)?;
        } else {
            self.call_value(resolve, Val::undef(), &[outcome], CallMode::Call)?;
        }
        Ok(())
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
        let resolving = self.create_resolving_functions(Val::from_cell(promise))?;
        let completion = self.call_value(
            then,
            thenable,
            &[resolving.resolve, resolving.reject],
            CallMode::Call,
        );
        match completion {
            Ok(_) => Ok(()),
            Err(Fail::Throw(reason)) => {
                self.call_value(resolving.reject, Val::undef(), &[reason], CallMode::Call)?;
                Ok(())
            }
            Err(fail @ Fail::Host(_)) => Err(fail),
        }
    }

    fn new_promise_object(&mut self, new_target: Val<'gc>) -> Result<Val<'gc>, Fail<'gc>> {
        // `OrdinaryCreateFromConstructor` for the promise internal slots
        // (ECMA-262 §27.2.3.1 step 3).
        let proto_value = self.get_str(new_target, "prototype")?;
        let proto = if self.is_object(proto_value)? {
            proto_value.cell.unwrap_or(self.promise_proto)
        } else {
            self.promise_proto
        };
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(KIND_PROMISE);
                cell.proto = token.field(proto);
                cell.primitive_id = PROMISE_PENDING;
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
                cell.target = token.field(promise_cell);
                cell.iter_done = false;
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
        let record = self
            .scope
            .alloc_with(|_| JsCell::blank(KIND_PROMISE_CAPABILITY))
            .map_err(fail_gc)?;
        let executor = self.native_promise_function(N_PROMISE_CAPABILITY_EXECUTOR, 2, record)?;
        let promise = self.construct(constructor, vec![executor])?;
        let Some(promise_cell) = promise.cell else {
            return Err(host("Promise constructor did not produce an object"));
        };
        self.scope
            .mutate_cell(record, |cell, token| {
                cell.target = token.field(promise_cell);
            })
            .map_err(fail_gc)?;
        let (_, resolve, reject) = self.capability_parts(record)?;
        if !self.is_callable(resolve)? || !self.is_callable(reject)? {
            return Err(
                self.type_error("Promise constructor did not provide callable resolving functions")
            );
        }
        Ok(record)
    }

    fn promise_is_constructor(&mut self, value: Val<'gc>) -> Result<bool, Fail<'gc>> {
        let Some(cell) = value.cell else {
            return Ok(false);
        };
        let object = self.scope.get(cell).map_err(fail_gc)?;
        Ok(object.kind == KIND_FUNCTION && object.constructable)
    }

    fn capability_parts(
        &mut self,
        capability: Gc<'gc, JsCell>,
    ) -> Result<(Val<'gc>, Val<'gc>, Val<'gc>), Fail<'gc>> {
        let promise = self
            .scope
            .read_field(capability, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise capability missing its promise"))?;
        let (resolve_imm, resolve_raw, reject_imm, reject_raw) = {
            let cell = self.scope.get(capability).map_err(fail_gc)?;
            (
                cell.capability_resolve.imm,
                cell.capability_resolve.edge.raw().raw(),
                cell.capability_reject.imm,
                cell.capability_reject.edge.raw().raw(),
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
                cell.primitive_id,
                cell.promise_result.imm,
                cell.promise_result.edge.raw().raw(),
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
                    cell.promise_fulfill_reactions.push(fulfill);
                    let mut reject = PromiseReaction {
                        handler: Slot::undef(),
                        capability: token.field(capability),
                    };
                    write_slot(token, &mut reject.handler, reject_handler);
                    cell.promise_reject_reactions.push(reject);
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
    fn resolve_promise(
        &mut self,
        promise: Gc<'gc, JsCell>,
        resolution: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        if resolution.same_object(Val::from_cell(promise)) {
            let error = self.make_error(
                self.type_error_proto,
                "TypeError",
                "A promise cannot resolve to itself",
            )?;
            return self.reject_promise(promise, error);
        }
        if !self.is_object(resolution)? {
            return self.fulfill_promise(promise, resolution);
        }
        let then = match self.get_str(resolution, "then") {
            Ok(value) => value,
            Err(Fail::Throw(reason)) => return self.reject_promise(promise, reason),
            Err(fail @ Fail::Host(_)) => return Err(fail),
        };
        if !self.is_callable(then)? {
            return self.fulfill_promise(promise, resolution);
        }
        self.microtasks.push_back(Microtask::Thenable {
            promise,
            thenable: resolution,
            then,
        });
        Ok(())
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
    fn reject_promise(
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
            if cell.kind != KIND_PROMISE {
                return Err(host("settling a non-promise object"));
            }
            if cell.primitive_id != PROMISE_PENDING {
                return Ok(());
            }
            let source = if rejection {
                &cell.promise_reject_reactions
            } else {
                &cell.promise_fulfill_reactions
            };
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
                if cell.primitive_id != PROMISE_PENDING {
                    return false;
                }
                write_slot(token, &mut cell.promise_result, result);
                cell.promise_fulfill_reactions.clear();
                cell.promise_reject_reactions.clear();
                cell.primitive_id = if rejection {
                    PROMISE_REJECTED
                } else {
                    PROMISE_FULFILLED
                };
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
                cell.proto = token.field(proto);
                cell.native_id = native_id;
                cell.length = f64::from(length);
                cell.target = token.field(target);
                cell
            })
            .map_err(fail_gc)?;
        self.def_val(
            cell,
            &PKey::Str("length".to_owned()),
            Val::number(f64::from(length)),
            false,
            false,
            true,
        )?;
        let empty = self.new_string("")?;
        self.def_val(
            cell,
            &PKey::Str("name".to_owned()),
            empty,
            false,
            false,
            true,
        )?;
        Ok(Val::from_cell(cell))
    }

    fn resolving_state(&mut self, callee: Val<'gc>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let Some(function) = callee.cell else {
            return Err(host("promise resolving function without a cell"));
        };
        let state = self
            .scope
            .read_field(function, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise resolving function missing its state"))?;
        if self.scope.get(state).map_err(fail_gc)?.kind != KIND_PROMISE_RESOLVING {
            return Err(host("promise resolving function target is not its state"));
        }
        Ok(state)
    }

    fn mark_resolving(&mut self, state: Gc<'gc, JsCell>) -> Result<bool, Fail<'gc>> {
        if self.scope.get(state).map_err(fail_gc)?.iter_done {
            return Ok(false);
        }
        self.scope
            .mutate_cell(state, |cell, _| cell.iter_done = true)
            .map_err(fail_gc)?;
        Ok(true)
    }

    fn resolving_promise(&mut self, state: Gc<'gc, JsCell>) -> Result<Gc<'gc, JsCell>, Fail<'gc>> {
        let promise = self
            .scope
            .read_field(state, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise resolving state missing its promise"))?;
        if self.scope.get(promise).map_err(fail_gc)?.kind != KIND_PROMISE {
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
        self.set_str(obj, "promise", promise, true)?;
        self.set_str(obj, "resolve", resolve, true)?;
        self.set_str(obj, "reject", reject, true)?;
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
        let on_finally = self.read_slot_field(record, |cell| &cell.promise_result)?;
        let ctor = self.read_slot_field(record, |cell| &cell.capability_resolve)?;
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
        self.read_slot_field(record, |cell| &cell.promise_result)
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
        let reason = self.read_slot_field(record, |cell| &cell.promise_result)?;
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
            self.create_data_index(values, index as u32, Val::undef())?;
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
            self.create_data_index(values, index as u32, Val::undef())?;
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
            self.create_data_index(errors, index as u32, Val::undef())?;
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
        self.set_str(obj, "status", status_val, true)?;
        let key = if fulfill { "value" } else { "reason" };
        self.set_str(obj, key, argument, true)?;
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
        if self.scope.get(record).map_err(fail_gc)?.iter_done {
            return Ok(None);
        }
        self.scope
            .mutate_cell(record, |cell, _| cell.iter_done = true)
            .map_err(fail_gc)?;
        let index = self.scope.get(record).map_err(fail_gc)?.number;
        let state = self
            .scope
            .read_field(record, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise element record missing its combinator state"))?;
        if self.scope.get(state).map_err(fail_gc)?.kind != KIND_PROMISE_COMBINATOR {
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
        let capability = self.combinator_capability(state)?;
        let (_, resolve, _) = self.capability_parts(capability)?;
        self.call_value(resolve, Val::undef(), &[values], CallMode::Call)?;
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
        let count = self.scope.get(state).map_err(fail_gc)?.length - 1.0;
        self.scope
            .mutate_cell(state, |cell, _| cell.length = count)
            .map_err(fail_gc)?;
        Ok(count == 0.0)
    }

    fn bump_combinator_count(
        &mut self,
        state: Gc<'gc, JsCell>,
        delta: f64,
    ) -> Result<(), Fail<'gc>> {
        let count = self.scope.get(state).map_err(fail_gc)?.length + delta;
        self.scope
            .mutate_cell(state, |cell, _| cell.length = count)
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
                cell.target = token.field(capability);
                cell.parent = token.field(values_cell);
                cell.length = 1.0;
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
            .read_field(state, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("combinator state missing its capability"))?;
        if self.scope.get(capability).map_err(fail_gc)?.kind != KIND_PROMISE_CAPABILITY {
            return Err(host("combinator state target is not a capability"));
        }
        Ok(capability)
    }

    fn combinator_values(&mut self, state: Gc<'gc, JsCell>) -> Result<Val<'gc>, Fail<'gc>> {
        let values = self
            .scope
            .read_field(state, |cell| &cell.parent)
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
                cell.target = token.field(state);
                cell.number = index;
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
            .read_field(sibling_fn, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("settled element sibling missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind != KIND_PROMISE_ELEMENT {
            return Err(host("settled element sibling target is not its record"));
        }
        debug_assert_eq!(
            self.scope.get(record).map_err(fail_gc)?.number,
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
            .read_field(function, |cell| &cell.target)
            .map_err(fail_gc)?
            .ok_or_else(|| host("promise callback missing its record"))?;
        if self.scope.get(record).map_err(fail_gc)?.kind != KIND_PROMISE_ELEMENT {
            return Err(host("promise callback target is not its record"));
        }
        Ok(record)
    }

    fn read_slot_field(
        &mut self,
        cell: Gc<'gc, JsCell>,
        selector: impl for<'a> Fn(&'a JsCell) -> &'a Slot,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let (imm, raw) = {
            let object = self.scope.get(cell).map_err(fail_gc)?;
            let slot = selector(object);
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
                write_slot(token, &mut cell.promise_result, on_finally);
                write_slot(token, &mut cell.capability_resolve, ctor);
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
                write_slot(token, &mut cell.promise_result, value);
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
                &PKey::Str("message".to_owned()),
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
            &PKey::Str("errors".to_owned()),
            errors_array,
            true,
            false,
            true,
        )?;
        Ok(obj)
    }

    /// `InstallErrorCause` (ECMA-262 §20.5.8.1): when options is an object with
    /// a `"cause"` property, the value becomes a non-enumerable own property.
    fn install_error_cause(&mut self, obj: Val<'gc>, options: Val<'gc>) -> Result<(), Fail<'gc>> {
        if !self.is_object(options)? {
            return Ok(());
        }
        let key = PKey::Str("cause".to_owned());
        if !self.own_has(options, &key)? {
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
    fn make_aggregate_error_instance(&mut self) -> Result<Val<'gc>, Fail<'gc>> {
        let proto = self.aggregate_error_proto;
        let cell = self
            .scope
            .alloc_with(|token| {
                let mut cell = JsCell::blank(crate::cell::KIND_ERROR);
                cell.proto = token.field(proto);
                "AggregateError".clone_into(&mut cell.name);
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
            &PKey::Str("errors".to_owned()),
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
            self.array_push_value(array, value)?;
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
}
