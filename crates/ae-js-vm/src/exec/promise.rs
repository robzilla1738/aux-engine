//! Promise objects and promise jobs.
//!
//! Spec: ECMA-262 §27.2.1 (promise abstract operations), §27.2.2 (promise jobs),
//! §27.2.3.1 (`Promise` constructor), §27.2.4.6–7 (`reject` / `resolve`),
//! §27.2.5.1 (`catch`), §27.2.5.4 (`then`), and §27.2.5.4.1 (`PerformPromiseThen`).
//! `@@species` is absent in this tier, so `then` uses the intrinsic `%Promise%`
//! constructor rather than `SpeciesConstructor`.

use ae_gc::Gc;
use ae_gc::cage::CompressedPtr;

use super::exec_run::{fail_gc, write_slot};
use super::{CallMode, Fail, Interp, Microtask, PKey, Val, host};
use crate::cell::{
    JsCell, KIND_FUNCTION, KIND_PROMISE, KIND_PROMISE_CAPABILITY, KIND_PROMISE_RESOLVING,
    PromiseReaction, Slot,
};
use crate::native::{
    N_PROMISE_CAPABILITY_EXECUTOR, N_PROMISE_REJECT_FUNCTION, N_PROMISE_RESOLVE_FUNCTION,
};

const PROMISE_PENDING: u32 = 0;
const PROMISE_FULFILLED: u32 = 1;
const PROMISE_REJECTED: u32 = 2;
const CAP_RESOLVE_SET: u32 = 1;
const CAP_REJECT_SET: u32 = 2;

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

    /// `Promise.prototype.then` (ECMA-262 §27.2.5.4). Because `@@species` is
    /// absent, the result capability always uses the intrinsic `%Promise%`.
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
        let intrinsic = Val::from_cell(self.promise_ctor);
        let capability = self.new_promise_capability(intrinsic)?;
        let (result, _, _) = self.capability_parts(capability)?;
        self.perform_promise_then(promise, on_fulfilled, on_rejected, capability)?;
        Ok(result)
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
        let flags = self.scope.get(record).map_err(fail_gc)?.primitive_id;
        if flags & (CAP_RESOLVE_SET | CAP_REJECT_SET) != 0 {
            return Err(self.type_error("Promise resolving functions were captured twice"));
        }
        self.scope
            .mutate_cell(record, |cell, token| {
                write_slot(token, &mut cell.capability_resolve, resolve);
                write_slot(token, &mut cell.capability_reject, reject);
                cell.primitive_id = CAP_RESOLVE_SET | CAP_REJECT_SET;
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
